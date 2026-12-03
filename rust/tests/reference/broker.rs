use super::*;
use futures_util::StreamExt;
use lapin::{BasicProperties, options::*, types::FieldTable};
use std::time::Duration;
impl Case {
    pub(super) async fn rpc(&self, route: &str, body: &Value) -> Result<Value> {
        let c = &self.channel;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let q = c
                    .queue_declare(
                        route.into(),
                        QueueDeclareOptions::durable(),
                        FieldTable::default(),
                    )
                    .await?;
                if q.consumer_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            Ok::<_, lapin::Error>(())
        })
        .await??;
        let queue = c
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
        let mut receiver = c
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
        let props = BasicProperties::default()
            .with_reply_to(queue.name().clone())
            .with_correlation_id(queue.name().clone());
        c.basic_publish(
            "erp".into(),
            route.into(),
            BasicPublishOptions::default(),
            &serde_json::to_vec(body)?,
            props,
        )
        .await?
        .await?;
        let reply = tokio::time::timeout(Duration::from_secs(5), receiver.next())
            .await?
            .context("broker cancelled")??;
        assert_eq!(
            reply.properties.correlation_id().as_ref(),
            Some(queue.name())
        );
        c.basic_cancel(receiver.tag(), BasicCancelOptions::default())
            .await?;
        Ok(serde_json::from_slice(&reply.data)?)
    }
}
