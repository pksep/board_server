use super::*;
use crate::{
    auth::Session,
    http::{ApiError, with_session},
};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request as HttpRequest},
    middleware,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

struct Probe {
    app: Router,
    logs: Arc<Mutex<Vec<Value>>>,
    calls: Arc<AtomicUsize>,
}
impl Probe {
    fn new() -> Self {
        let logs = Arc::new(Mutex::new(vec![]));
        let sink = logs.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new()
            .route("/probe", get(|| async { Json(json!({"unchanged":42})) }))
            .route(
                "/probe/fail",
                get(|| async { ApiError(StatusCode::INTERNAL_SERVER_ERROR, "original failure") }),
            )
            .route_layer(middleware::from_fn(move |req: Request, next: Next| {
                let count = count.clone();
                async move {
                    let start = std::time::Instant::now();
                    count.fetch_add(1, Ordering::Relaxed);
                    let session = if req.headers()["authorization"] == "Bearer revoked" {
                        Err(ApiError(StatusCode::UNAUTHORIZED, "revoked"))
                    } else {
                        Ok(Session {
                            id: 7,
                            cookie: None,
                            access_token: Some("active".into()),
                        })
                    };
                    with_session(req, next, session, start).await
                }
            }))
            .layer(
                tower_http::cors::CorsLayer::new()
                    .allow_origin(HeaderValue::from_static("https://erp.example"))
                    .expose_headers([axum::http::HeaderName::from_static("server-timing")]),
            )
            .layer(middleware::from_fn(move |req: Request, next: Next| {
                let sink = sink.clone();
                async move { trace_with(req, next, |v| sink.lock().unwrap().push(v)).await }
            }));
        Self { app, calls, logs }
    }
    async fn get(
        &self,
        url: &str,
        token: &str,
        id: Option<&str>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut req = HttpRequest::get(url)
            .header("authorization", format!("Bearer {token}"))
            .header("origin", "https://erp.example");
        if let Some(id) = id {
            req = req.header("x-request-id", id);
        }
        let r = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = r.into_parts();
        (
            parts.status,
            parts.headers,
            serde_json::from_slice(&to_bytes(body, 65536).await.unwrap()).unwrap(),
        )
    }
}
#[tokio::test]
async fn logs_correlate_without_query_or_credential() {
    let p = Probe::new();
    let (s, h, body) = p
        .get("/probe?search=private-value", "active", Some("request-123"))
        .await;
    assert_eq!(s, 200);
    assert_eq!(body, json!({"unchanged":42}));
    assert_eq!(h["x-request-id"], "request-123");
    let timing = h["server-timing"].to_str().unwrap();
    let (app, auth) = timing
        .strip_prefix("app;dur=")
        .unwrap()
        .split_once(", auth;dur=")
        .unwrap();
    for n in [app, auth] {
        assert!(n.contains('.') && n.parse::<f64>().unwrap() >= 0.);
    }
    assert!(
        h["access-control-expose-headers"]
            .to_str()
            .unwrap()
            .contains("Server-Timing")
    );
    assert!(!h.contains_key("set-cookie"));
    assert_eq!(p.calls.load(Ordering::Relaxed), 1);
    let logs = p.logs.lock().unwrap();
    let line = logs.iter().find(|v| v["route"] == "/probe").unwrap();
    assert_eq!(line["req"]["id"], "request-123");
    assert!(line["authDuration"].as_f64().unwrap() >= 0.);
    let text = json!(&*logs).to_string();
    assert!(!text.contains("private-value"));
    assert!(!text.contains("Bearer active"));
}
#[tokio::test]
async fn rejected_authentication_has_timing() {
    let p = Probe::new();
    let (s, h, b) = p.get("/probe", "revoked", None).await;
    assert_eq!(s, 401);
    assert_eq!(b["message"], "revoked");
    assert!(h["server-timing"].to_str().unwrap().contains("auth;dur="));
    assert_eq!(p.calls.load(Ordering::Relaxed), 1);
}
#[tokio::test]
async fn handler_failure_and_invalid_request_id() {
    let p = Probe::new();
    let (s, h, b) = p.get("/probe/fail", "active", Some("unsafe value")).await;
    assert_eq!(s, 500);
    assert_eq!(b["message"], "original failure");
    let id = h["x-request-id"].to_str().unwrap();
    assert_eq!(id, uuid::Uuid::parse_str(id).unwrap().to_string());
    assert!(h["server-timing"].to_str().unwrap().contains("auth;dur="));
}
fn exception(f: Failure, status: u16, logged: &str, message: Value) {
    let id = "sample-req-123";
    assert_eq!(f.status.as_u16(), status);
    assert_eq!(
        f.log("GET", "/api/test-endpoint", id),
        json!({"level":"error","message":logged,"context":"HTTP GET /api/test-endpoint reqId=sample-req-123"})
    );
    assert_eq!(
        f.body(Some(id)),
        json!({"statusCode":status,"message":message,"reqId":id})
    );
}
#[test]
fn http_exception_preserves_body() {
    exception(
        Failure::http(StatusCode::BAD_REQUEST, json!({"message":"Bad request"})),
        400,
        "Bad request",
        json!({"message":"Bad request"}),
    );
}
#[test]
fn internal_error_keeps_detail_in_log() {
    exception(
        Failure::internal(Some("Something went wrong")),
        500,
        "Something went wrong",
        json!("Internal server error"),
    );
}
#[test]
fn unknown_exception_has_generic_message() {
    exception(
        Failure::internal(None),
        500,
        "Unknown error",
        json!("Internal server error"),
    );
}
