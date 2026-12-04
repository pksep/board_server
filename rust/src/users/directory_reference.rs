//! user-directory.spec.ts, exercising the ERP HTTP boundary and the records handed to storage.
use super::*;
use crate::auth::Auth;
use axum::{Router, http::HeaderMap, routing::get};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn employee() -> Value {
    json!({"id":42,"tabel":"0042","login":"Иванов И.И."})
}
struct Directory {
    auth: Auth,
    last: tokio::sync::Mutex<Option<Instant>>,
    requests: Arc<Mutex<Vec<HeaderMap>>>,
    writes: Mutex<Vec<Value>>,
    reply: Arc<Mutex<(StatusCode, Value)>>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Directory {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Directory {
    async fn new() -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reply = Arc::new(Mutex::new((StatusCode::OK, json!([employee()]))));
        let (history, result) = (requests.clone(), reply.clone());
        let app = Router::new().route(
            "/api/users/list/true/false",
            get(move |headers: HeaderMap| {
                history.lock().unwrap().push(headers);
                let (status, value) = result.lock().unwrap().clone();
                async move { (status, Json(value)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let auth = Auth::with_test_erp(format!("http://{}/api/", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            auth,
            last: Default::default(),
            requests,
            writes: Default::default(),
            server,
            reply,
        }
    }
    async fn ensure(&self, token: Option<&str>, success: bool) {
        refresh_directory(&self.auth, &self.last, token, async |rows| {
            self.writes.lock().unwrap().extend(rows);
            if success { Ok(()) } else { Err(INVALID) }
        })
        .await;
    }
    async fn read(&self) {
        self.ensure(Some("erp-session"), true).await;
    }
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

#[tokio::test]
async fn canonical_url_only_missing_employees() {
    let d = Directory::new().await;
    d.read().await;
    let calls = d.requests.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["cookie"], "access_token=erp-session");
    assert_eq!(calls[0]["compress"], "no-compress");
    assert_eq!(*d.writes.lock().unwrap(), vec![employee()]);
}
#[tokio::test]
async fn coalesces_concurrent_and_recent_reads() {
    let d = Directory::new().await;
    tokio::join!(
        d.ensure(Some("erp-bearer"), true),
        d.ensure(Some("erp-bearer"), true)
    );
    d.read().await;
    let calls = d.requests.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["cookie"], "access_token=erp-bearer");
    assert_eq!(calls[0]["compress"], "no-compress");
    assert!(!calls[0].contains_key("authorization"));
    assert_eq!(*d.writes.lock().unwrap(), vec![employee()]);
}
#[tokio::test]
async fn refresh_after_sixty_seconds() {
    let d = Directory::new().await;
    d.read().await;
    *d.last.lock().await = Some(Instant::now() - Duration::from_millis(60001));
    d.read().await;
    assert_eq!(d.calls(), 2);
}
#[tokio::test]
async fn missing_and_basic_credentials_skip_directory() {
    let d = Directory::new().await;
    for headers in [HeaderMap::new(), {
        let mut h = HeaderMap::new();
        h.insert("authorization", "Basic something".parse().unwrap());
        h
    }] {
        let tokens = crate::auth::candidates(&headers, None).unwrap_or_default();
        d.ensure(tokens.first().map(String::as_str), true).await;
    }
    assert_eq!(d.calls(), 0);
    assert!(d.writes.lock().unwrap().is_empty());
}
#[tokio::test]
async fn strips_roles_and_excludes_banned() {
    let d = Directory::new().await;
    let mut row = employee();
    row["role"] = json!("admin");
    d.reply.lock().unwrap().1 = json!([row,{"id":43,"tabel":"0043","login":"Blocked","ban":true}]);
    d.read().await;
    assert_eq!(*d.writes.lock().unwrap(), vec![employee()]);
}
async fn rejects(snapshot: Value) {
    let d = Directory::new().await;
    d.reply.lock().unwrap().1 = snapshot;
    d.read().await;
    assert!(d.writes.lock().unwrap().is_empty());
}
#[tokio::test]
async fn rejects_object() {
    rejects(json!({"error":"not a directory"})).await;
}
#[tokio::test]
async fn rejects_duplicate_number() {
    let mut other = employee();
    other["id"] = json!(43);
    rejects(json!([employee(), other])).await;
}
#[tokio::test]
async fn rejects_duplicate_erp_id() {
    let mut other = employee();
    other["tabel"] = json!("0043");
    rejects(json!([employee(), other])).await;
}
#[tokio::test]
async fn rejects_missing_number() {
    rejects(json!([employee(),{"id":43,"login":"No service number"}])).await;
}
#[tokio::test]
async fn rejects_zero_id() {
    let mut other = employee();
    other["id"] = json!(0);
    other["tabel"] = json!("0043");
    rejects(json!([employee(), other])).await;
}
#[tokio::test]
async fn retries_after_erp_failure() {
    let d = Directory::new().await;
    d.reply.lock().unwrap().0 = StatusCode::SERVICE_UNAVAILABLE;
    d.read().await;
    d.reply.lock().unwrap().0 = StatusCode::OK;
    d.read().await;
    assert_eq!(d.calls(), 2);
    assert_eq!(*d.writes.lock().unwrap(), vec![employee()]);
}
#[tokio::test]
async fn retries_after_database_failure() {
    let d = Directory::new().await;
    d.ensure(Some("erp-session"), false).await;
    d.read().await;
    assert_eq!(d.calls(), 2);
    assert_eq!(*d.writes.lock().unwrap(), vec![employee(), employee()]);
}
