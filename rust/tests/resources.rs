mod support;
use anyhow::{Result, ensure};
use lapin::{
    BasicProperties, Channel,
    options::*,
    types::{FieldTable, ShortString},
};
use serde_json::{Value, json};
use std::time::Duration;
use support::{ROUTE, TestDb};
use tokio::time::{sleep, timeout};

async fn publish(
    ch: &Channel,
    route: &str,
    body: &[u8],
    properties: BasicProperties,
) -> Result<()> {
    ch.basic_publish(
        "erp".into(),
        route.into(),
        BasicPublishOptions::default(),
        body,
        properties,
    )
    .await?
    .await?;
    Ok(())
}
async fn request(ch: &Channel, dest: &ShortString) -> Result<()> {
    publish(
        ch,
        ROUTE,
        b"{}",
        BasicProperties::default()
            .with_reply_to(dest.clone())
            .with_correlation_id("check".into()),
    )
    .await
}
async fn receive(ch: &Channel, dest: &ShortString, deadline: Duration) -> Result<Option<Value>> {
    let delivery = timeout(deadline, async {
        loop {
            if let Some(msg) = ch
                .basic_get(dest.clone(), BasicGetOptions { no_ack: true })
                .await?
            {
                return Ok::<_, lapin::Error>(msg);
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await;
    let Ok(message) = delivery else {
        return Ok(None);
    };
    let message = message?;
    ensure!(
        message
            .delivery
            .properties
            .correlation_id()
            .as_ref()
            .map(|s| s.as_str())
            == Some("check")
    );
    Ok(Some(serde_json::from_slice(&message.delivery.data)?))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires isolated PostgreSQL and RabbitMQ"]
async fn production_resources_over_rabbitmq() -> Result<()> {
    let f = TestDb::new().await?;
    let result = exercise(&f).await;
    f.finish().await?;
    result
}

async fn exercise(f: &TestDb) -> Result<()> {
    f.migrate("up")?;
    sqlx::query("CREATE SCHEMA resources")
        .execute(&f.db)
        .await?;
    let mut url = f.url.clone();
    url.query_pairs_mut()
        .append_pair("options", "-csearch_path=resources");
    let db = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::raw_sql(include_str!("resources-fixture.sql"))
        .execute(&db)
        .await?;
    let _server = f.start(&url, None, None)?;
    let ch = &f.channel;
    timeout(Duration::from_secs(10), async {
        loop {
            let queue = ch
                .queue_declare(
                    ROUTE.into(),
                    QueueDeclareOptions::durable(),
                    FieldTable::default(),
                )
                .await?;
            if queue.consumer_count() == 1 {
                return Ok::<_, lapin::Error>(());
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await??;
    let reply = ch
        .queue_declare(
            "".into(),
            QueueDeclareOptions {
                exclusive: true,
                auto_delete: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    let dest = reply.name();
    let check = |ids: Vec<i32>| async move {
        request(ch, dest).await?;
        ensure!(
            receive(ch, dest, Duration::from_secs(3)).await? == Some(json!({"resourceIds":ids}))
        );
        Ok::<_, anyhow::Error>(())
    };
    check(vec![8, 45, 2147483647]).await?;
    sqlx::query("UPDATE projects SET production_in_progress_column_ids='{}'")
        .execute(&db)
        .await?;
    check(vec![13]).await?;
    sqlx::query(
        "UPDATE projects SET production_in_progress_column_ids='{11}',show_in_production=false",
    )
    .execute(&db)
    .await?;
    check(vec![13]).await?;
    for table in ["tasks", "board_columns", "boards", "projects"] {
        sqlx::query(&format!(r#"UPDATE {table} SET "deletedAt"=now()"#))
            .execute(&db)
            .await?;
        check(vec![]).await?;
        sqlx::query(&format!(r#"UPDATE {table} SET "deletedAt"=NULL"#))
            .execute(&db)
            .await?;
    }
    publish(
        ch,
        "board.production-planning.changed",
        b"{}",
        BasicProperties::default(),
    )
    .await?;
    publish(ch, ROUTE, b"{", BasicProperties::default()).await?;
    check(vec![13]).await?;
    sqlx::query("ALTER TABLE tasks RENAME TO tasks_unavailable")
        .execute(&db)
        .await?;
    request(ch, dest).await?;
    sleep(Duration::from_millis(80)).await;
    sqlx::query("ALTER TABLE tasks_unavailable RENAME TO tasks")
        .execute(&db)
        .await?;
    ensure!(receive(ch, dest, Duration::from_secs(3)).await? == Some(json!({"resourceIds":[13]})));
    sqlx::query("ALTER TABLE tasks RENAME TO tasks_unavailable")
        .execute(&db)
        .await?;
    request(ch, dest).await?;
    ensure!(
        receive(ch, dest, Duration::from_millis(700))
            .await?
            .is_none()
    );
    sqlx::query("ALTER TABLE tasks_unavailable RENAME TO tasks")
        .execute(&db)
        .await?;
    check(vec![13]).await?;
    db.close().await;
    Ok(())
}
