//! Task snapshot cases from task-comment-counters.service.spec.ts.
use super::*;
use axum::{Router, routing::post};
use std::sync::{Arc, Mutex};

struct Fixture {
    auth: Auth,
    calls: Arc<Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort()
    }
}

impl Fixture {
    async fn new(status: StatusCode, rows: Value) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let requests = calls.clone();
        let router = Router::new().route(
            "/api/comments/counters",
            post(move |Json(body): Json<Value>| {
                requests.lock().unwrap().push(body);
                let response = rows.clone();
                async move { (status, Json(response)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let auth = Auth::with_test_erp(format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            auth,
            calls,
            server,
        }
    }
    async fn attach(&self, cards: &mut [Value]) -> ApiResult<()> {
        let session = Session {
            id: 7,
            cookie: None,
            access_token: Some("isolated-session".into()),
        };
        Gateway {
            auth: &self.auth,
            key: Some("test-only-counter-gateway-key-not-production".into()),
        }
        .attach(&session, &HeaderMap::new(), cards)
        .await
    }
}

#[tokio::test]
async fn enriches_nested_and_flat_snapshots_in_one_call() {
    let f = Fixture::new(
        StatusCode::OK,
        json!([{"entityId":151,"total":5,"unread":0},{"entityId":64,"total":0,"unread":0}]),
    )
    .await;
    let mut cards = [json!({"id":151,"subtasks":[{"id":64}]}), json!({"id":64})];
    f.attach(&mut cards).await.unwrap();
    assert_eq!(
        *f.calls.lock().unwrap(),
        vec![json!({"entityType":"tasks","entityIds":[151,64],"markRead":false,"totalsOnly":true})]
    );
    assert_eq!(cards[0]["commentsCount"], 5);
    assert_eq!(cards[0]["subtasks"][0]["commentsCount"], 0);
    assert_eq!(cards[1]["commentsCount"], 0);
}

#[tokio::test]
async fn empty_page_makes_no_requests() {
    let f = Fixture::new(StatusCode::OK, json!([])).await;
    f.attach(&mut []).await.unwrap();
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn failed_service_preserves_original_snapshots() {
    let f = Fixture::new(StatusCode::SERVICE_UNAVAILABLE, json!({})).await;
    let mut cards = [json!({"id":151})];
    assert_eq!(
        f.attach(&mut cards).await.unwrap_err().0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(cards[0].get("commentsCount").is_none());
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn disconnected_counter_read_retries_but_mark_read_is_sent_once() {
    use tokio::io::AsyncReadExt;
    for mark in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 1024];
            assert!(first.read(&mut buffer).await.unwrap() > 0);
            drop(first);
            let router = Router::new().route(
                "/",
                post(|| async { Json(json!([{"entityId":7,"total":3,"unread":1}])) }),
            );
            axum::serve(listener, router).await.unwrap();
        });
        let request = Auth::with_test_erp(format!("http://{address}"))
            .client
            .post(format!("http://{address}/"))
            .json(&json!({"entityIds":[7],"markRead":mark}));
        let result = fetch_counters(request, mark).await;
        server.abort();
        if mark {
            assert!(matches!(
                result,
                Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, _))
            ));
        } else {
            let values = result.unwrap();
            assert_eq!((values[0].entity_id, values[0].total), (7, 3));
        }
    }
}
