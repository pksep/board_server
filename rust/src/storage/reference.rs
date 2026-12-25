use super::*;
use axum::{Router, extract::Request};
use std::sync::{Arc, Mutex};

struct Fixture {
    store: Store,
    bucket_requests: Arc<Mutex<Vec<String>>>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort()
    }
}
impl Fixture {
    async fn new() -> Self {
        let requests = Arc::new(Mutex::new(vec![]));
        let history = requests.clone();
        let mock=Router::new().fallback(move |r:Request| {
            history.lock().unwrap().push(format!("{} {}",r.method(),r.uri()));
            async {([("content-type","application/xml")],r#"<LocationConstraint xmlns="http://s3.amazonaws.com/doc/2006-03-01/">sep-1</LocationConstraint>"#)}
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let internal_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let store = Store::connect(
            Endpoints {
                bucket: "board-prod".into(),
                internal_url,
                public_url: base("https://minio.example/").unwrap(),
                local_url: Some(base("http://minio.local:9000/").unwrap()),
                offline: vec!["board.local".into()],
            },
            Credentials::new("admin", "password", None, None, "fixture"),
            true,
        )
        .await
        .unwrap();
        Self {
            store,
            bucket_requests: requests,
            server,
        }
    }
    async fn upload(&self, name: &str, mime: &str, headers: &HeaderMap) -> Value {
        self.store
            .presigned_upload(
                headers,
                &File {
                    file_name: name.into(),
                    mime_type: mime.into(),
                    size: 1,
                    object_name: None,
                },
            )
            .await
            .unwrap()
    }
}
fn check_key<'a>(r: &'a Value, ext: &str) -> &'a str {
    let key = r["objectName"].as_str().unwrap();
    let uuid = key
        .strip_prefix("task-content/")
        .unwrap()
        .strip_suffix(ext)
        .unwrap();
    assert_eq!(uuid.len(), 36);
    assert_eq!(Uuid::parse_str(uuid).unwrap().to_string(), uuid);
    key
}
fn verify_signed(r: &Value, host: &str, key: &str) {
    let url = Url::parse(r["presignedUrl"].as_str().unwrap()).unwrap();
    assert_eq!(url.origin().ascii_serialization(), host);
    assert_eq!(url.path(), format!("/board-prod/{key}"));
    assert_eq!(r["publicUrl"], format!("{host}/board-prod/{key}"));
    let params = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(params["X-Amz-Expires"], "3600");
    assert!(params["X-Amz-Credential"].contains("/sep-1/s3/"));
    assert!(!params["X-Amz-Signature"].is_empty());
}

#[tokio::test]
async fn concurrent_bucket_creation_requires_ownership_and_read_access() {
    for (code, readable, allowed) in [
        ("BucketAlreadyOwnedByYou", true, true),
        ("BucketAlreadyOwnedByYou", false, false),
        ("BucketAlreadyExists", true, false),
    ] {
        let methods = Arc::new(Mutex::new(Vec::new()));
        let recorded = methods.clone();
        let mock = Router::new().fallback(move |request: Request| {
            let method = request.method().as_str().to_owned();
            let policy = request
                .uri()
                .query()
                .is_some_and(|query| query.contains("policy"));
            recorded.lock().unwrap().push(method.clone());
            async move {
                let (status, body) = match method.as_str() {
                    "GET" => (
                        StatusCode::NOT_FOUND,
                        "<Error><Code>NoSuchBucket</Code></Error>".into(),
                    ),
                    "PUT" if !policy => (
                        StatusCode::CONFLICT,
                        format!("<Error><Code>{code}</Code></Error>"),
                    ),
                    "HEAD" if !readable => (StatusCode::FORBIDDEN, String::new()),
                    _ => (StatusCode::OK, String::new()),
                };

                (status, [("content-type", "application/xml")], body)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let result = Store::connect(
            Endpoints {
                bucket: "board-test".into(),
                internal_url: url.clone(),
                public_url: url,
                local_url: None,
                offline: vec![],
            },
            Credentials::new("test", "local", None, None, "fixture"),
            true,
        )
        .await;
        server.abort();
        assert_eq!(result.is_ok(), allowed);
        let expected = match (code, readable) {
            ("BucketAlreadyOwnedByYou", true) => vec!["GET", "PUT", "HEAD", "PUT"],
            ("BucketAlreadyOwnedByYou", false) => vec!["GET", "PUT", "HEAD"],
            _ => vec!["GET", "PUT"],
        };
        assert_eq!(*methods.lock().unwrap(), expected);
    }
}

#[tokio::test]
async fn public_mp4_same_bucket_and_region() {
    let f = Fixture::new().await;
    let r = f.upload("demo.MP4", "video/mp4", &HeaderMap::new()).await;
    verify_signed(&r, "https://minio.example", check_key(&r, ".mp4"));
    assert!(
        f.bucket_requests
            .lock()
            .unwrap()
            .iter()
            .any(|v| v.starts_with("GET /board-prod") && v.contains("location"))
    );
}
#[tokio::test]
async fn webm_extension_from_mime() {
    let f = Fixture::new().await;
    let r = f.upload("recording", "video/webm", &HeaderMap::new()).await;
    check_key(&r, ".webm");
}
#[tokio::test]
async fn offline_host_uses_local_endpoint() {
    let f = Fixture::new().await;
    let mut h = HeaderMap::new();
    h.insert("host", "board.local:8080".parse().unwrap());
    let r = f.upload("photo.png", "image/png", &h).await;
    verify_signed(&r, "http://minio.local:9000", check_key(&r, ".png"));
}
