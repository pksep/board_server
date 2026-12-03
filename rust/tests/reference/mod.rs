//! Tests translated from the TypeScript suites at b03509c. Fixtures and expected
//! values come from those suites. HTTP requests go to the real board binary.
use super::support::{Server, TestDb};
use anyhow::{Context, Result, ensure};
use axum::{Json, Router};
use futures_util::FutureExt;
use reqwest::{Client, Method};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::panic::AssertUnwindSafe;
use upstream::Upstream;

async fn auth_check(Json(body): Json<Value>) -> Json<Value> {
    let identity = match body["token"].as_str() {
        Some("qa.activity-owner.token") => (98300, "Activity owner", "activity-owner"),
        Some("qa.activity-first.token") => (98301, "Activity first", "activity-first"),
        Some("qa.activity-second.token") => (98302, "Activity second", "activity-second"),
        Some("qa.activity-outsider.token") => (98303, "Activity outsider", "activity-outsider"),
        Some("qa.service.token") => (7, "Admin.A.A", "service-7"),
        Some("qa.project.token") => (42, "User 42", "prj-42"),
        Some("qa.member.token") => (20, "User 20", "prj-20"),
        Some("qa.nonmember.token") => (30, "User 30", "prj-30"),
        Some("qa.read-owner.token") => (10, "User 10", "prj-10"),
        Some("qa.reader.token") => (17, "Reader", "reader-17"),
        Some("qa.page.token") => (7, "User 7", "page-7"),
        Some("isolated-session") => (7, "Counter reader", "counter-reader"),
        Some("qa.owner.token") => (1, "Gantt Owner", "gantt-owner"),
        Some("qa.outsider.token") => (2, "Gantt Outsider", "gantt-outsider"),
        Some("qa.date-owner.token") => (1, "Date Owner", "date-owner"),
        Some("qa.date-outsider.token") => (2, "Date Outsider", "date-outsider"),
        Some("qa.date-second.token") => (3, "Date second executor", "date-second-executor"),
        Some("qa.column-owner.token") => (1, "column-owner", "column-status-owner"),
        Some("qa.column-outsider.token") => (2, "column-outsider", "column-status-outsider"),
        Some("qa.archive-owner.token") => (1, "Owner", "archive-owner"),
        Some("qa.archive-outsider.token") => (2, "Outsider", "archive-outsider"),
        Some("qa.time-owner.token") => (88001, "Time owner", "time-owner"),
        Some("qa.time-member.token") => (88002, "Time member", "time-member"),
        Some("qa.time-outsider.token") => (88003, "Time outsider", "time-outsider"),
        Some("qa.prod-owner.token") => (1, "Production Owner", "production-owner"),
        Some("qa.prod-member.token") => (2, "Production Member", "production-member"),
        Some("qa.prod-outsider.token") => (3, "Production Outsider", "production-outsider"),
        _ => return Json(json!({"ok":false})),
    };
    let (initial, role) = match identity.0 {
        88001 => ("TO", "-"),
        88002 => ("TM", "-"),
        88003 => ("TX", "admin"),
        _ => (identity.1, "-"),
    };
    Json(
        json!({"ok":true,"user":{"id":identity.0,"login":identity.1,"tabel":identity.2,"initial":initial,"role":role}}),
    )
}

pub struct Case {
    db: PgPool,
    server: Server,
    upstream: Upstream,
    http: Client,
    channel: lapin::Channel,
}

impl Case {
    async fn run<F>(setup: &str, check: F) -> Result<()>
    where
        F: AsyncFnOnce(&Case) -> Result<()>,
    {
        Self::run_with_auth(setup, true, check).await
    }

    async fn run_with_auth<F>(setup: &str, central: bool, check: F) -> Result<()>
    where
        F: AsyncFnOnce(&Case) -> Result<()>,
    {
        let db = TestDb::new().await?;
        let outcome = AssertUnwindSafe(async {
            db.migrate("up")?;
            sqlx::raw_sql(setup).execute(&db.db).await?;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let authority = format!("http://{}", listener.local_addr()?);
            let upstream = Upstream::default();
            let service = upstream.router();
            let mut authorities = tokio::task::JoinSet::new();
            authorities.spawn(async move { axum::serve(listener, service).await });
            let case = Case {
                db: db.db.clone(),
                channel: db.channel.clone(),
                upstream,
                server: db.start(
                    &db.url,
                    central.then_some(authority.as_str()),
                    Some(&authority),
                )?,
                http: Client::builder().no_proxy().build()?,
            };
            check(&case).await
        })
        .catch_unwind()
        .await;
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
        let (actual, body) = self.response(user, method.clone(), path, data).await?;
        ensure!(
            actual == status,
            "{method} {path}: expected {status}, got {actual}: {body}"
        );
        Ok(body)
    }

    async fn response(
        &self,
        user: Option<&str>,
        method: Method,
        path: &str,
        data: Option<&Value>,
    ) -> Result<(u16, Value)> {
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
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)
                .with_context(|| format!("JSON response: {actual} {text}"))?
        };
        Ok((actual, body))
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

macro_rules! legacy_case {
    ($name:ident, $setup:expr, |$t:ident| $body:block) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "requires isolated PostgreSQL, RabbitMQ and MinIO"]
        async fn $name() -> Result<()> {
            Case::run_with_auth($setup, false, async |$t: &Case| {
                $body;
                Ok(())
            })
            .await
        }
    };
}
mod access_tokens;
mod accounts;
mod activity_feed;
mod archive;
mod broker;
mod columns;
mod comment_responses;
mod counters;
mod dates;
mod events;
mod gantt;
mod pagination;
mod production;
mod project_operations;
mod task_services;
mod time_report;
mod upstream;
mod user_messages;
