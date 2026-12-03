use anyhow::{Context, Result};
use futures_util::StreamExt;
use lapin::{BasicProperties, Connection, options::*, types::FieldTable};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub struct Rpc(pub tokio::sync::watch::Receiver<Option<Arc<Connection>>>);

impl Rpc {
    // Each request owns its callback channel. Its exclusive queue is removed when the consumer closes.
    pub async fn preferences(&self, user: i64) -> Result<Value> {
        let connection = self.0.borrow().clone().context("RabbitMQ is unavailable")?;
        let channel = connection.create_channel().await?;
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            let queue = channel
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
            let correlation = queue.name().clone();
            let mut consumer = channel
                .basic_consume(
                    queue.name().clone(),
                    "".into(),
                    BasicConsumeOptions {
                        no_ack: true,
                        ..Default::default()
                    },
                    FieldTable::default(),
                )
                .await?;
            let properties = BasicProperties::default()
                .with_reply_to(queue.name().clone())
                .with_correlation_id(correlation.clone())
                .with_expiration("3000".into())
                .with_content_type("application/json".into());
            channel
                .basic_publish(
                    "erp".into(),
                    "board.notifications.preferences".into(),
                    BasicPublishOptions::default(),
                    &serde_json::to_vec(&serde_json::json!({"userId":user}))?,
                    properties,
                )
                .await?
                .await?;
            while let Some(msg) = consumer.next().await {
                let msg = msg?;
                if msg.properties.correlation_id().as_ref() == Some(&correlation) {
                    let v: Value = serde_json::from_slice(&msg.data)?;
                    anyhow::ensure!(
                        v.as_object().is_some_and(|o| o
                            .values()
                            .all(|v| v.as_str().and_then(crate::time::parse_date).is_some())),
                        "Invalid subscription preferences"
                    );
                    return Ok(v);
                }
            }
            anyhow::bail!("broker cancelled reply consumer")
        })
        .await;
        let _ = channel.close(200, "RPC complete".into()).await;
        result.context("notification preferences timed out")?
    }
}
