use crate::http::App;
use axum::{
    Json, Router,
    extract::Request,
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    routing::{get, put},
};
use serde_json::{Value, json};
use std::time::Instant;
#[derive(Clone)]
pub struct AuthTime(pub f64);
#[derive(Clone)]
pub(crate) struct Failure {
    status: StatusCode,
    public: Value,
    detail: String,
}
impl Failure {
    pub(crate) fn http(status: StatusCode, public: Value) -> Self {
        let detail = public
            .as_str()
            .or_else(|| public["message"].as_str())
            .unwrap_or_else(|| status.canonical_reason().unwrap_or("HTTP error"))
            .to_owned();
        Self {
            status,
            public,
            detail,
        }
    }
    fn internal(message: Option<&str>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            public: json!("Internal server error"),
            detail: message.unwrap_or("Unknown error").into(),
        }
    }
    fn body(&self, id: Option<&str>) -> Value {
        let mut body = json!({"statusCode":self.status.as_u16(),"message":self.public});
        if let Some(id) = id {
            body["reqId"] = json!(id);
        }
        body
    }
    fn log(&self, method: &str, path: &str, id: &str) -> Value {
        json!({"level":"error","message":self.detail,"context":format!("HTTP {method} {path} reqId={id}")})
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let mut res = (self.status, Json(self.body(None))).into_response();
        res.extensions_mut().insert(self);
        res
    }
}

#[cfg(test)]
mod reference;

pub async fn trace(req: Request, next: Next) -> Response {
    trace_with(req, next, |record| eprintln!("{record}")).await
}
async fn trace_with(req: Request, next: Next, log: impl Fn(Value)) -> Response {
    let method = req.method().to_string();
    let path = req.uri().path().to_owned();
    let start = Instant::now();
    let id = req
        .headers()
        .get("x-request-id")
        .filter(|h| {
            let b = h.as_bytes();
            !b.is_empty()
                && b.len() <= 128
                && b.iter()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-'))
        })
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).unwrap());
    use futures_util::FutureExt;
    let mut res = match std::panic::AssertUnwindSafe(next.run(req))
        .catch_unwind()
        .await
    {
        Ok(r) => r,
        Err(panic) => Failure::internal(
            panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied()),
        )
        .into_response(),
    };
    let request_id = id.to_str().expect("validated ASCII request id");
    if let Some(failure) = res.extensions_mut().remove::<Failure>() {
        log(failure.log(&method, &path, request_id));
        *res.body_mut() = axum::body::Body::from(failure.body(Some(request_id)).to_string());
        res.headers_mut().remove(axum::http::header::CONTENT_LENGTH);
    }
    let mut record = json!({"req":{"id":request_id,"method":method},"route":path,"statusCode":res.status().as_u16()});
    let mut timing = format!("app;dur={:.3}", start.elapsed().as_secs_f64() * 1000.);
    if let Some(auth) = res.extensions().get::<AuthTime>() {
        record["authDuration"] = json!(auth.0);
        timing.push_str(&format!(", auth;dur={:.3}", auth.0))
    }
    if let Some(exposed) = res
        .headers()
        .get(axum::http::header::ACCESS_CONTROL_EXPOSE_HEADERS)
        .and_then(|v| v.to_str().ok())
    {
        let canonical = exposed
            .split(',')
            .map(|name| {
                let name = name.trim();
                if name.eq_ignore_ascii_case("server-timing") {
                    "Server-Timing"
                } else {
                    name
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        if let Ok(value) = HeaderValue::from_str(&canonical) {
            res.headers_mut()
                .insert(axum::http::header::ACCESS_CONTROL_EXPOSE_HEADERS, value);
        }
    }
    log(record);
    res.headers_mut().insert("x-request-id", id);
    res.headers_mut()
        .insert("server-timing", HeaderValue::from_str(&timing).unwrap());
    res
}
pub fn routes() -> Router<App> {
    let doc: Value =
        serde_json::from_str(include_str!("openapi.json")).expect("bundled API specification");
    let docs = utoipa_swagger_ui::SwaggerUi::new("/api/docs")
        .external_url_unchecked("/api/docs-json", doc)
        .config(
            utoipa_swagger_ui::Config::new(["/api/docs-json"])
                .with_credentials(true)
                .persist_authorization(true),
        );
    Router::new().merge(docs)
        // JSON flow syntax is also a valid YAML 1.2 document.
        .route("/api/docs-yaml",get(||async{([("content-type","application/yaml")],include_str!("openapi.json"))}))
        .nest_service("/static",tower_http::services::ServeDir::new("static"))
        .route("/queues",get(||async{Html("<!doctype html><html lang=ru><meta charset=utf-8><title>Очереди доски</title><h1>Очереди фоновых заданий</h1><p>На сервере доски нет зарегистрированных очередей фоновых заданий.</p></html>")}))
        .route("/queues/api/queues",get(||async{Json(json!({"queues":[]}))}))
        .route("/queues/api/redis/stats",get(||async{Json(json!({}))}))
        .route("/queues/api/queues/pause",put(||async{Json(json!({"message":"All queues paused"}))}))
        .route("/queues/api/queues/resume",put(||async{Json(json!({"message":"All queues resumed"}))}))
        .route("/queues/api/queues/{*unknown}",axum::routing::any(||async{(StatusCode::NOT_FOUND,Json(json!({"error":"Queue not found"})))}))
}
