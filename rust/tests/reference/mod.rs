//! Tests translated from the TypeScript suites at b03509c. Fixtures and expected
//! values come from those suites. HTTP requests go to the real board binary.
use super::support::{Server, TestDb};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    routing::{get, post},
};
use futures_util::FutureExt;
use reqwest::{Client, Method};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::panic::AssertUnwindSafe;

pub struct Case {
    db: PgPool,
    server: Server,
    http: Client,
}

impl Case {
    async fn run<F>(setup: &str, check: F) -> Result<()>
    where
        F: AsyncFnOnce(&Case) -> Result<()>,
    {
        let db = TestDb::new().await?;
        let outcome = AssertUnwindSafe(async {
            db.migrate("up")?;
            sqlx::raw_sql(setup).execute(&db.db).await?;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let authority = format!("http://{}", listener.local_addr()?);
            let service = Router::new()
                .route("/api/auth/check", post(|Json(body):Json<Value>|async move {
                    let id = match body["token"].as_str() {Some("qa.owner.token")=>1,Some("qa.outsider.token")=>2,_=>0};
                    Json(json!({"ok":id>0,"user":{"id":id,"login":if id==1 {"Gantt Owner"} else {"Gantt Outsider"},
                        "tabel":if id==1 {"gantt-owner"} else {"gantt-outsider"}}}))
                }))
                .route("/api/authorization/me",get(||async {Json(json!({"permissions":[
                    {"resource_code":"production.tasks","action":"view"},{"resource_code":"general.projects","action":"view"},
                    {"resource_code":"general.time-tracking","action":"view"},{"resource_code":"general.time-tracking","action":"create"}]}))}))
                .route("/api/comments/counters",post(|Json(body):Json<Value>|async move {
                    Json(body["entityIds"].as_array().unwrap().iter().map(|id|json!({"entityId":id,"total":0,"unread":0})).collect::<Vec<_>>())
                }));
            let authority_task=tokio::spawn(async move {axum::serve(listener,service).await});
            let result = {
                let case=Case { db:db.db.clone(),server:db.start(&db.url,Some(&authority),Some(&authority))?,http:Client::builder().no_proxy().build()? };
                check(&case).await
            };
            authority_task.abort();
            result
        }).catch_unwind().await;
        db.finish().await?;
        match outcome {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    async fn request(
        &self,
        user: Option<&str>,
        method: Method,
        path: &str,
        data: Option<&Value>,
        status: u16,
    ) -> Result<Value> {
        let mut req = self
            .http
            .request(method.clone(), format!("{}/api{path}", self.server.address))
            .header("origin", "https://board.test");
        if let Some(token) = user {
            req = req.bearer_auth(token)
        }
        if let Some(body) = data {
            req = req.json(body)
        }
        let res = req.send().await?;
        let actual = res.status().as_u16();
        let text = res.text().await?;
        ensure!(
            actual == status,
            "{method} {path}: expected {status}, got {actual}: {text}"
        );
        if text.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_str(&text).context("JSON response")
        }
    }
    async fn get(&self, path: &str) -> Result<Value> {
        self.request(Some("qa.owner.token"), Method::GET, path, None, 200)
            .await
    }
    async fn sql(&self, sql: &str) -> Result<()> {
        sqlx::raw_sql(sql).execute(&self.db).await?;
        Ok(())
    }
}

// Each expansion has its own database and a separate result in cargo test.
macro_rules! reference_test {
    ($name:ident, $setup:expr, |$case:ident| $body:block) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "requires isolated PostgreSQL, RabbitMQ and MinIO"]
        async fn $name() -> anyhow::Result<()> {
            Case::run($setup, async |$case: &Case| {
                $body;
                Ok(())
            })
            .await
        }
    };
}

mod gantt;
