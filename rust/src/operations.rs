use crate::http::App;
use axum::{
    Json, Router,
    extract::Request,
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::{Html, Response},
    routing::{get, put},
};
use serde_json::{Value, json};
use std::time::Instant;
#[derive(Clone)]
pub struct AuthTime(pub f64);
pub async fn trace(req: Request, next: Next) -> Response {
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
    let mut res = next.run(req).await;
    let mut timing = format!("app;dur={:.3}", start.elapsed().as_secs_f64() * 1000.);
    if let Some(auth) = res.extensions().get::<AuthTime>() {
        timing.push_str(&format!(", auth;dur={:.3}", auth.0))
    }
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
