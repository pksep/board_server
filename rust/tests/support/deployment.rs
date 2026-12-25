//! Deployment startup checks from scripts/verify-docker-migrations.cjs at b03509c.
use super::support::{Server, TestDb};
use anyhow::{Context, Result, ensure};
use sqlx::{Connection, PgConnection};
use std::{process::Command, time::Duration};

async fn release_after_both_starts(mut guard: PgConnection) -> Result<()> {
    // Make both startups contend for the same migration lock before either can
    // build indexes. The two processes use independent database sessions.
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
                 AND pid<>pg_backend_pid() AND query LIKE 'SELECT pg%advisory_lock(%'",
            )
            .fetch_one(&mut guard)
            .await?;
            if waiting == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, sqlx::Error>(())
    })
    .await
    .context("both deployment processes should reach the migration lock")??;
    guard.close().await?;
    Ok(())
}

async fn concurrent_starts(f: &TestDb) -> Result<()> {
    let mut guard = PgConnection::connect(f.url.as_str()).await?;
    sqlx::query("SELECT pg_advisory_lock(hashtext('board_schema_migrations'))")
        .execute(&mut guard)
        .await?;
    let release = tokio::spawn(release_after_both_starts(guard));
    let servers = std::thread::scope(|threads| -> Result<[Server; 2]> {
        let start = || f.start(&f.url, None, None);
        let a = threads.spawn(start);
        let b = threads.spawn(start);
        Ok([
            a.join().expect("first startup")?,
            b.join().expect("second startup")?,
        ])
    });
    release.await??;
    let servers = servers?;
    let http = reqwest::Client::new();
    for server in &servers {
        let docs = http
            .get(format!("{}/api/docs-json", server.address))
            .header(reqwest::header::ORIGIN, "https://board.test")
            .send()
            .await?;
        ensure!(docs.status().is_success());
    }
    drop(servers);
    let applied: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM "SequelizeMeta""#)
        .fetch_one(&f.db)
        .await?;
    ensure!(usize::try_from(applied)? == super::EXPECTED_MIGRATIONS);
    ensure!(f.migrate("up")?.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires isolated PostgreSQL, RabbitMQ and MinIO"]
async fn parallel_starts_apply_once_and_serve() -> Result<()> {
    let fixture = TestDb::new().await?;
    let result = concurrent_starts(&fixture).await;
    fixture.finish().await?;
    result
}

fn expect_blocked(f: &TestDb, message: &str) -> Result<()> {
    let out = Command::new(env!("CARGO_BIN_EXE_board-server"))
        .env("DATABASE_URL", f.url.as_str())
        .env("RABBITMQ_URL", "amqp://127.0.0.1:0")
        .env("REDIS_URL", "")
        .output()?;
    let errors = String::from_utf8(out.stderr)?;
    ensure!(out.status.code() == Some(1));
    ensure!(errors.contains(message), "{errors}");
    ensure!(!errors.contains("HTTP listening"));
    Ok(())
}

async fn failed_starts(f: &TestDb) -> Result<()> {
    sqlx::query("CREATE TABLE activity_events(id integer PRIMARY KEY)")
        .execute(&f.db)
        .await?;
    expect_blocked(f, "Applying 20260723185000-create-activity-events")?;
    let recorded: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM "SequelizeMeta""#)
        .fetch_one(&f.db)
        .await?;
    ensure!(recorded == 0);

    sqlx::raw_sql(r#"DROP TABLE activity_events; INSERT INTO "SequelizeMeta" VALUES ('20260723185000-create-activity-events.js')"#).execute(&f.db).await?;
    expect_blocked(f, "Migration history exists on an empty database")?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and RabbitMQ"]
async fn failed_migration_blocks_server_startup() -> Result<()> {
    let fixture = TestDb::new().await?;
    let result = failed_starts(&fixture).await;
    fixture.finish().await?;
    result
}
