use super::*;
use futures_util::StreamExt;
use lapin::{BasicProperties, options::*, types::FieldTable};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires isolated PostgreSQL, RabbitMQ and MinIO"]
async fn board_serves_and_resumes_delivery_after_broker_outages() -> Result<()> {
    let mut db = TestDb::new().await?;
    let result = broker_outages(&mut db).await;
    db.finish().await?;
    result
}

async fn broker_outages(db: &mut TestDb) -> Result<()> {
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::{sleep, timeout};

    db.migrate("up")?;
    sqlx::raw_sql(include_str!("columns.sql"))
        .execute(&db.db)
        .await?;
    let changes = db.listener("board.production-planning.changed").await?;
    let target = db.rabbit.socket_addrs(|| Some(5672))?[0];
    let proxy = TcpListener::bind("127.0.0.1:0").await?;
    db.rabbit
        .set_port(Some(proxy.local_addr()?.port()))
        .expect("AMQP URL supports a port");

    let auth = TcpListener::bind("127.0.0.1:0").await?;
    let authority = format!("http://{}", auth.local_addr()?);
    let upstream = Upstream::default();
    let service = upstream.router();
    let mut jobs = tokio::task::JoinSet::new();
    jobs.spawn(async move { axum::serve(auth, service).await });
    let t = Case {
        db: db.db.clone(),
        channel: db.channel.clone(),
        server: db.start(&db.url, Some(&authority), Some(&authority))?,
        upstream,
        http: Client::builder().no_proxy().build()?,
    };

    // Drop the first handshake, then interrupt an established connection in the same process.
    drop(timeout(Duration::from_secs(5), proxy.accept()).await??);
    let owner = Some("qa.column-owner.token");
    for title in ["Created while starting offline", "Created after disconnect"] {
        let task = t
            .request(
                owner,
                Method::POST,
                "/columns/1/tasks",
                Some(&json!({"title":title})),
                201,
            )
            .await?;
        assert_eq!(task["title"], title);
        t.request(
            owner,
            Method::GET,
            "/activity/task-feed?scope=notifications",
            None,
            503,
        )
        .await?;

        let (mut client, _) = timeout(Duration::from_secs(15), proxy.accept()).await??;
        let mut peer = TcpStream::connect(target).await?;
        tokio::select! {
            end = tokio::io::copy_bidirectional(&mut client, &mut peer) => anyhow::bail!("broker connection ended early: {end:?}"),
            result = async {
                assert_eq!(t.rpc(crate::support::ROUTE, &json!({})).await?, json!({"resourceIds":[]}));
                timeout(Duration::from_secs(5), async {
                    loop {
                        if let Some(event) = t.channel.basic_get(changes.name().clone(), BasicGetOptions { no_ack: true }).await? {
                            assert_eq!(serde_json::from_slice::<Value>(&event.delivery.data)?, json!({"pattern":"board.production-planning.changed","data":{}}));
                            break;
                        }
                        sleep(Duration::from_millis(25)).await;
                    }
                    Ok::<_, anyhow::Error>(())
                }).await?
            } => result?,
        }
    }
    Ok(())
}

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
