use super::*;
use lapin::{
    BasicProperties,
    options::{BasicPublishOptions, QueueDeclareOptions},
    types::FieldTable,
};
use std::time::Duration;

reference_test!(broker_authentication_without_browser_cookies, "", |t| {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let q = t
                .channel
                .queue_declare(
                    "board-service.user-events".into(),
                    QueueDeclareOptions::durable(),
                    FieldTable::default(),
                )
                .await?;
            if q.consumer_count() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let data = json!({"entity":{"id":81,"login":"Before","tabel":"0081"}});
    t.channel
        .basic_publish(
            "erp".into(),
            "user.create".into(),
            BasicPublishOptions::default(),
            &serde_json::to_vec(&data)?,
            BasicProperties::default(),
        )
        .await?
        .await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM users WHERE erp_id='81')")
                .fetch_one(&t.db)
                .await?
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert!(t.upstream.calls().is_empty());
});
