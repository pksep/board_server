use super::{Realtime, Room};
use anyhow::{Result, anyhow};
use futures_util::StreamExt;
use redis::{
    Client,
    aio::{ConnectionManager, PubSub},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::{sync::Mutex, task::JoinHandle};

#[derive(Serialize, Deserialize)]
pub(super) enum Broadcast {
    Room {
        room: Room,
        event: String,
        payload: Value,
    },
    Notify {
        users: Option<Vec<i32>>,
        event: String,
        payload: Value,
    },
    Relocated {
        source: i32,
        destination: i32,
        tasks: Vec<i32>,
        payload: Value,
    },
}

#[derive(Serialize, Deserialize)]
struct Message {
    source: String,
    broadcast: Broadcast,
}

pub(super) struct RedisBus {
    source: String,
    channel: String,
    publisher: Mutex<Option<ConnectionManager>>,
    listener: Mutex<Option<JoinHandle<()>>>,
}

async fn subscribe(client: &Client, channel: &str) -> redis::RedisResult<PubSub> {
    let mut subscriber = client.get_async_pubsub().await?;
    subscriber.subscribe(channel).await?;
    Ok(subscriber)
}

impl RedisBus {
    pub(super) async fn connect(url: &str, channel: String, local: Realtime) -> Result<Self> {
        let client = Client::open(url).map_err(|_| anyhow!("Invalid Redis configuration"))?;
        let (publisher, subscriber) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(
                client.get_connection_manager(),
                subscribe(&client, &channel)
            )
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| anyhow!("Board Redis transport unavailable"))?;
        let source = uuid::Uuid::new_v4().to_string();
        let listener = tokio::spawn(receive(
            local,
            client,
            channel.clone(),
            source.clone(),
            subscriber,
        ));
        Ok(Self {
            source,
            channel,
            publisher: Mutex::new(Some(publisher)),
            listener: Mutex::new(Some(listener)),
        })
    }

    pub(super) async fn publish(&self, broadcast: Broadcast) {
        let Some(mut connection) = self.publisher.lock().await.clone() else {
            return;
        };
        let message = Message {
            source: self.source.clone(),
            broadcast,
        };
        if let Ok(bytes) = serde_json::to_vec(&message) {
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                redis::cmd("PUBLISH")
                    .arg(&self.channel)
                    .arg(bytes)
                    .query_async::<i64>(&mut connection),
            )
            .await;
            if !matches!(result, Ok(Ok(_))) {
                eprintln!("Board Redis broadcast unavailable");
            }
        }
    }

    pub(super) async fn close(&self) {
        if let Some(listener) = self.listener.lock().await.take() {
            listener.abort();
            let _ = listener.await;
        }
        self.publisher.lock().await.take();
    }
}

async fn receive(
    local: Realtime,
    client: Client,
    channel: String,
    source: String,
    mut subscriber: PubSub,
) {
    loop {
        {
            let mut stream = subscriber.on_message();
            while let Some(message) = stream.next().await {
                let Ok(message) = serde_json::from_slice::<Message>(message.get_payload_bytes())
                else {
                    continue;
                };
                if message.source == source {
                    continue;
                }
                match message.broadcast {
                    Broadcast::Room {
                        room,
                        event,
                        payload,
                    } => local.local_emit(room, &event, &payload).await,
                    Broadcast::Notify {
                        users,
                        event,
                        payload,
                    } => local.local_notify(users.as_deref(), &event, &payload).await,
                    Broadcast::Relocated {
                        source,
                        destination,
                        tasks,
                        payload,
                    } => {
                        local
                            .local_relocated(source, destination, &tasks, &payload)
                            .await
                    }
                }
            }
        }
        drop(subscriber);
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if let Ok(active) = subscribe(&client, &channel).await {
                subscriber = active;
                break;
            }
        }
        if let Some(ns) = local.io.of("/board") {
            let _ = ns.emit("board:resync", &[(); 0]).await;
        }
    }
}
