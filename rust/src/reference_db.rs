//! Isolated database for testing service transactions directly, including failure and retry paths.
use anyhow::{Context, Result, ensure};
use futures_util::FutureExt;
use sqlx::PgPool;
use std::panic::AssertUnwindSafe;

pub async fn run<F>(setup: &str, migrated: bool, check: F) -> Result<()>
where
    F: AsyncFnOnce(&PgPool) -> Result<()>,
{
    let mut url = reqwest::Url::parse(
        &std::env::var("BOARD_RUST_TEST_DATABASE_URL")
            .context("isolated test database required")?,
    )?;
    ensure!(
        matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            && url
                .path()
                .trim_start_matches('/')
                .starts_with("board_rust_test"),
        "expected local test database"
    );
    let admin = PgPool::connect(url.as_str()).await?;
    let name = format!("board_rust_test_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await?;
    url.set_path(&name);
    let result = AssertUnwindSafe(async {
        if migrated {
            crate::migrations::run(url.as_str(), "up", None).await?;
        }
        let db = PgPool::connect(url.as_str()).await?;
        let outcome = AssertUnwindSafe(async {
            sqlx::raw_sql(setup).execute(&db).await?;
            check(&db).await
        })
        .catch_unwind()
        .await;
        db.close().await;
        match outcome {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
    .catch_unwind()
    .await;
    // A server-side connection can still be winding down after its client closes.
    // This database belongs solely to this invocation and uses a generated UUID.
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await?;
    admin.close().await;
    match result {
        Ok(r) => r,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

macro_rules! db_case {
    ($name:ident,$setup:expr,|$db:ident|$body:block) => {
        db_case!($name, $setup, true, |$db| $body);
    };
    ($name:ident,$setup:expr,$migrated:expr,|$db:ident|$body:block) => {
        #[tokio::test]
        #[ignore = "requires isolated PostgreSQL"]
        async fn $name() -> anyhow::Result<()> {
            crate::reference_db::run($setup, $migrated, async |$db: &sqlx::PgPool| {
                $body;
                Ok(())
            })
            .await
        }
    };
}
pub(crate) use db_case;
