use std::{env, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use futures_util::StreamExt;
use lapin::{
    BasicProperties, Channel, Confirmation, Connection, ConnectionProperties, ExchangeKind,
    message::Delivery, options::*, types::FieldTable,
};
use serde_json::json;
use sqlx::{PgPool, postgres::PgPoolOptions};

const ROUTE: &str = "board.production-planning.resources";
const RESOURCE_QUERY: &str = include_str!("production_resources.sql");

async fn resource_ids(db: &PgPool) -> Result<Vec<i32>> {
    // ERP waits ten seconds including AMQP delivery and reply.
    let query = || sqlx::query_scalar::<_, i32>(RESOURCE_QUERY).fetch_all(db);
    let ids = tokio::time::timeout(Duration::from_secs(9), async {
        if let Ok(ids) = query().await {
            return Ok(ids);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        query().await
    })
    .await??;
    Ok(ids)
}

// Match the Nest RPC client's correlation and optional X-Request-ID matching.
fn reply_properties(request: &BasicProperties) -> BasicProperties {
    let mut reply = BasicProperties::default().with_delivery_mode(1);
    if let Some(id) = request.correlation_id() {
        reply = reply.with_correlation_id(id.clone());
    }
    if let Some(headers) = request.headers() {
        reply = reply.with_headers(headers.clone());
    }
    if let Some(expiration) = request.expiration() {
        reply = reply.with_expiration(expiration.clone());
    }
    reply
}

async fn respond(db: &PgPool, channel: &Channel, request: Delivery) -> Result<()> {
    if request.routing_key.as_str() != ROUTE
        || serde_json::from_slice::<serde_json::Value>(&request.data).is_err()
    {
        request
            .reject(BasicRejectOptions { requeue: false })
            .await?;
        return Ok(());
    }
    let Some(destination) = request.properties.reply_to() else {
        request.ack(BasicAckOptions::default()).await?;
        return Ok(());
    };
    let ids = match resource_ids(db).await {
        Ok(ids) => ids,
        Err(error) => {
            // An empty list would incorrectly remove valid executors from planning.
            eprintln!("Resource query failed: {error}");
            request
                .reject(BasicRejectOptions { requeue: false })
                .await?;
            return Ok(());
        }
    };

    let body = serde_json::to_vec(&json!({ "resourceIds": ids }))?;
    let confirmed = channel
        .basic_publish(
            "".into(),
            destination.clone(),
            BasicPublishOptions::default(),
            &body,
            reply_properties(&request.properties),
        )
        .await?
        .await?;
    ensure!(
        matches!(confirmed, Confirmation::Ack(_)),
        "broker did not confirm reply"
    );
    request.ack(BasicAckOptions::default()).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;
    let broker_url = env::var("RABBITMQ_URL").context("RABBITMQ_URL is required")?;
    let db = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await?;
    let connection = Connection::connect(&broker_url, ConnectionProperties::default()).await?;
    let channel = connection.create_channel().await?;
    channel
        .exchange_declare(
            "erp".into(),
            ExchangeKind::Topic,
            ExchangeDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    channel
        .queue_declare(
            ROUTE.into(),
            QueueDeclareOptions::durable(),
            FieldTable::default(),
        )
        .await?;
    channel
        .queue_bind(
            ROUTE.into(),
            "erp".into(),
            ROUTE.into(),
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await?;
    channel.basic_qos(1, BasicQosOptions::default()).await?;
    channel
        .confirm_select(ConfirmSelectOptions::default())
        .await?;

    let mut consumer = channel
        .basic_consume(
            ROUTE.into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await?;
    while let Some(delivery) = consumer.next().await {
        respond(&db, &channel, delivery?).await?;
    }
    bail!("broker cancelled resource consumer")
}

#[cfg(test)]
mod tests {
    use super::*;
    use lapin::types::AMQPValue;

    #[test]
    fn reply_preserves_request_tracking_and_expiration() {
        let mut headers = FieldTable::default();
        headers.insert("X-Request-ID".into(), AMQPValue::LongString("trace".into()));
        let request = BasicProperties::default()
            .with_correlation_id("rpc".into())
            .with_headers(headers)
            .with_expiration("10000".into())
            .with_reply_to("original-caller".into());

        let reply = reply_properties(&request);
        assert_eq!(reply.correlation_id(), request.correlation_id());
        assert_eq!(reply.headers(), request.headers());
        assert_eq!(reply.expiration(), request.expiration());
        assert!(reply.reply_to().is_none());
        assert_eq!(reply.delivery_mode(), &Some(1));
    }
}
