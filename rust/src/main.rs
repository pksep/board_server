use std::{env, sync::Arc, time::Duration};
use tokio::sync::watch;
mod activity;
mod admin;
mod auth;
mod boards;
mod browse;
mod column_query;
mod columns;
mod comments;
mod filters;
mod http;
mod huly;
mod mcp;
mod mcp_tools;
mod migrations;
mod operations;
mod permissions;
mod planning;
mod projects;
mod realtime;
#[cfg(test)]
mod reference_db;
mod rpc;
mod storage;
mod tags;
mod task_fields;
mod task_move;
mod task_views;
mod task_write;
mod tasks;
mod time;
mod users;
mod validation;
mod workload_query;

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

async fn respond(
    db: &PgPool,
    channel: &Channel,
    rt: &realtime::Realtime,
    request: Delivery,
) -> Result<()> {
    let Ok(body) = serde_json::from_slice::<serde_json::Value>(&request.data) else {
        request
            .reject(BasicRejectOptions { requeue: false })
            .await?;
        return Ok(());
    };
    if request.routing_key.as_str().starts_with("user.") {
        match users::event(db, rt, request.routing_key.as_str(), body).await {
            Ok(()) => {
                request.ack(BasicAckOptions::default()).await?;
            }
            Err(error) => {
                eprintln!("User event failed: {error:?}");
                request
                    .reject(BasicRejectOptions { requeue: false })
                    .await?;
            }
        }
        return Ok(());
    }
    if request.routing_key.as_str() == planning::DATES {
        loop {
            match planning::apply_dates(db, body.clone()).await {
                Ok(()) => {
                    request.ack(BasicAckOptions::default()).await?;
                    return Ok(());
                }
                Err(planning::ProjectionError::Invalid) => {
                    request
                        .reject(BasicRejectOptions { requeue: false })
                        .await?;
                    return Ok(());
                }
                Err(planning::ProjectionError::Database(error)) => {
                    eprintln!("Applying production dates failed: {error}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    }
    let comment_reply = if request.routing_key.as_str() == activity::COMMENT {
        match activity::comment(db, rt, body.clone()).await {
            Ok(stored) => Some(json!(stored)),
            Err(err) => {
                eprintln!("Recording task comment failed: {err}");
                request
                    .reject(BasicRejectOptions { requeue: false })
                    .await?;
                return Ok(());
            }
        }
    } else {
        None
    };
    let Some(destination) = request.properties.reply_to() else {
        request.ack(BasicAckOptions::default()).await?;
        return Ok(());
    };
    let response = if let Some(reply) = comment_reply {
        reply
    } else if request.routing_key.as_str() == planning::READ {
        planning::read(db, body).await.unwrap_or_else(|err| {
            eprintln!("Reading planning work failed: {err}");
            json!({"status":503,"error":"Не удалось получить работы исполнителя"})
        })
    } else {
        match resource_ids(db).await {
            Ok(ids) => planning::resources(&ids),
            Err(error) => {
                // An empty list would incorrectly remove valid executors from planning.
                eprintln!("Resource query failed: {error}");
                request
                    .reject(BasicRejectOptions { requeue: false })
                    .await?;
                return Ok(());
            }
        }
    };

    let body = serde_json::to_vec(&response)?;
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
    if let Ok(file) = env::var("BOARD_ENV_FILE") {
        dotenvy::from_path(file)?;
    } else {
        for path in ["env/.production.env", ".env"] {
            if std::path::Path::new(path).is_file() {
                dotenvy::from_path(path)?;
            }
        }
    }
    let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;
    let mut args = env::args().skip(1);
    if let Some(command) = args.next() {
        if matches!(
            command.as_str(),
            "sync-users" | "import-huly-board" | "seed"
        ) {
            let args: Vec<_> = args.collect();
            let db = PgPoolOptions::new()
                .max_connections(2)
                .connect(&database_url)
                .await?;
            return match command.as_str() {
                "sync-users" => admin::sync(&db, &args).await,
                "import-huly-board" => huly::import(&db, &args).await,
                _ => admin::seed(&db).await,
            };
        }
        ensure!(
            command == "migrate",
            "Expected board-server [migrate up|down|status [name]]"
        );
        let action = args.next().context("Missing migration action")?;
        let name = args.next();
        ensure!(args.next().is_none(), "Unexpected migration argument");
        return migrations::run(&database_url, &action, name.as_deref()).await;
    }
    let broker_url = env::var("RABBITMQ_URL").context("RABBITMQ_URL is required")?;
    migrations::run(&database_url, "up", None).await?;
    let max_uses = env::var("DB_POOL_MAX_USES")
        .ok()
        .and_then(|n| n.parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(10_000);
    let db = PgPoolOptions::new()
        .max_connections(50)
        .min_connections(5)
        .acquire_timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(30))
        .test_before_acquire(false)
        .before_acquire(move |conn, _| Box::pin(async move {
            // This round trip also checks that an idle connection is still alive.
            sqlx::query_scalar("SELECT set_config('board.pool_uses', (coalesce(nullif(current_setting('board.pool_uses',true),''),'1')::bigint+1)::text, false)::bigint <= $1")
                .bind(max_uses).fetch_one(conn).await
        }))
        .connect(&database_url)
        .await?;
    if env::var("INIT_SEP").as_deref() == Ok("true") {
        admin::seed(&db).await?;
    }
    let auth = auth::Auth::from_env()?;
    let (socket, mut rt) = realtime::Realtime::new(
        db.clone(),
        auth.clone(),
        env::var("BOARD_SOCKET_PATH").unwrap_or_else(|_| "/api/socket.io".into()),
    );
    if let Some(url) = env::var("REDIS_URL").ok().filter(|v| !v.is_empty()) {
        let database = reqwest::Url::parse(&database_url)?;
        let redis = reqwest::Url::parse(&url).map_err(|_| anyhow::anyhow!("Invalid Redis URL"))?;
        let channel = env::var("BOARD_SOCKET_REDIS_KEY")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                format!(
                    "board-socket:{}{}:{}",
                    format_args!(
                        "{}{}",
                        database.host_str().unwrap_or(""),
                        database.port().map(|v| format!(":{v}")).unwrap_or_default()
                    ),
                    database.path(),
                    redis.path()
                )
            });
        rt.connect_redis(&url, channel).await?;
    }
    let (broker, current) = watch::channel(None);
    let result = tokio::select! {
        result = http::serve(db.clone(), auth, socket, rt.clone(), rpc::Rpc(current)) => result,
        () = run_broker(&broker_url, &db, &rt, &broker) => unreachable!(),
    };
    if let Some(connection) = broker.send_replace(None) {
        close_broker(&connection).await;
    }
    result
}

async fn close_broker(connection: &Connection) {
    if connection.status().connected() {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            connection.close(200, "board disconnecting".into()),
        )
        .await;
    }
}

async fn run_broker(
    url: &str,
    db: &PgPool,
    rt: &realtime::Realtime,
    broker: &watch::Sender<Option<Arc<Connection>>>,
) {
    loop {
        match Connection::connect(url, ConnectionProperties::default()).await {
            Ok(connection) => {
                let connection = Arc::new(connection);
                if let Err(error) = consume(db, &connection, rt, broker).await {
                    eprintln!("Board message delivery interrupted: {error}");
                }
                broker.send_replace(None);
                close_broker(&connection).await;
            }
            Err(error) => eprintln!("Board message broker unavailable: {error}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! { _ = terminate.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

async fn consume(
    db: &PgPool,
    connection: &Arc<Connection>,
    rt: &realtime::Realtime,
    broker: &watch::Sender<Option<Arc<Connection>>>,
) -> Result<()> {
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
        .confirm_select(ConfirmSelectOptions::default())
        .await?;
    broker.send_replace(Some(connection.clone()));
    tokio::try_join!(
        consume_route(connection, db, rt, ROUTE),
        consume_route(connection, db, rt, planning::READ),
        consume_route(connection, db, rt, planning::DATES),
        consume_route(connection, db, rt, "user.*"),
        consume_route(connection, db, rt, activity::COMMENT),
        planning::publisher(db, &channel)
    )?;
    Ok(())
}

async fn consume_route(
    connection: &Connection,
    db: &PgPool,
    rt: &realtime::Realtime,
    route: &'static str,
) -> Result<()> {
    let channel = connection.create_channel().await?;
    let queue = if route == "user.*" {
        env::var("BOARD_USER_EVENTS_QUEUE").unwrap_or_else(|_| "board-service.user-events".into())
    } else {
        route.to_owned()
    };
    channel
        .queue_declare(
            queue.clone().into(),
            QueueDeclareOptions::durable(),
            FieldTable::default(),
        )
        .await?;
    channel
        .queue_bind(
            queue.clone().into(),
            "erp".into(),
            route.into(),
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
            queue.into(),
            "".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await?;
    while let Some(delivery) = consumer.next().await {
        respond(db, &channel, rt, delivery?).await?;
    }
    bail!("broker cancelled {route} consumer")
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
