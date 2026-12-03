use super::*;
use crate::reference_db::db_case;
use anyhow::{Context, Result, ensure};
use futures_util::SinkExt;
use jsonwebtoken::{EncodingKey, Header};
use sha2::{Digest, Sha256};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};
const SETUP: &str = r#"
INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") VALUES(1,'Reader','Reader','test-1',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(1,'Project','QA',1,now(),now());
INSERT INTO boards(id,title,project_id,"createdAt","updatedAt") VALUES(31,'Board',1,now(),now()),(32,'Another board',1,now(),now());
"#;
const KEY: &str = "board-local-test-signing-key";
const DEADLINE: Duration = Duration::from_secs(5);
type ClientSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Node {
    service: Realtime,
    client: ClientSocket,
    server: JoinHandle<std::io::Result<()>>,
}
impl Node {
    async fn start(db: &PgPool, url: &str, channel: &str, room: i32) -> Result<Self> {
        let (layer, mut service) = Realtime::new(
            db.clone(),
            Auth::isolated(None, None, KEY),
            "/socket.io".into(),
        );
        service.connect_redis(url, channel.into()).await?;
        let address = TcpListener::bind("127.0.0.1:0").await?;
        let mut req = format!(
            "ws://{}/socket.io/?EIO=4&transport=websocket",
            address.local_addr()?
        )
        .into_client_request()?;
        let board = jsonwebtoken::encode(
            &Header::default(),
            &json!({"id":1,"erpTokenHash":format!("{:x}",Sha256::digest("reader"))}),
            &EncodingKey::from_secret(KEY.as_bytes()),
        )?;
        req.headers_mut().insert(
            "cookie",
            format!("access_token=reader; board_token={board}").parse()?,
        );
        let server =
            tokio::spawn(
                async move { axum::serve(address, axum::Router::new().layer(layer)).await },
            );
        let (mut client, _) = tokio_tungstenite::connect_async(req).await?;
        ensure!(
            client
                .next()
                .await
                .context("opening socket")??
                .to_text()?
                .starts_with('0')
        );
        client.send(Message::text("40/board,")).await?;
        let mut node = Self {
            service,
            client,
            server,
        };
        node.event("activity:ready").await?;
        node.client
            .send(Message::text(format!(
                "42/board,{}",
                json!(["board:join",{"boardId":room}])
            )))
            .await?;
        node.event("board:joined").await?;
        Ok(node)
    }
    async fn event(&mut self, name: &str) -> Result<Value> {
        timeout(DEADLINE, async {
            while let Some(message) = self.client.next().await {
                let msg = message?;
                if !msg.is_text() {
                    continue;
                }
                let raw = msg.to_text()?;
                if raw == "2" {
                    self.client.send(Message::text("3")).await?;
                }
                if let Some(json) = raw.strip_prefix("42/board,") {
                    let packet: Value = serde_json::from_str(json)?;
                    if packet[0] == name {
                        return Ok(packet);
                    }
                }
            }
            anyhow::bail!("socket closed before {name}")
        })
        .await?
    }
    async fn close(mut self) -> Result<()> {
        self.client.close(None).await?;
        timeout(DEADLINE, self.service.close()).await?;
        self.server.abort();
        let _ = self.server.await;
        Ok(())
    }
}

fn redis_url() -> Result<reqwest::Url> {
    let u =
        reqwest::Url::parse(&std::env::var("REDIS_TEST_URL").context("isolated Redis required")?)?;
    ensure!(
        matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        "expected loopback Redis"
    );
    Ok(u)
}

// Only this node's loopback TCP connections are interrupted. The Redis server remains available.
struct Link {
    url: String,
    control: mpsc::Sender<(bool, oneshot::Sender<()>)>,
    server: JoinHandle<()>,
}
impl Link {
    async fn start(remote: &reqwest::Url) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut url = remote.clone();
        url.set_port(Some(listener.local_addr()?.port()))
            .map_err(|_| anyhow::anyhow!("port"))?;
        let target = (
            remote.host_str().unwrap().to_owned(),
            remote.port().unwrap_or(6379),
        );
        let (control, mut commands) = mpsc::channel::<(bool, oneshot::Sender<()>)>(1);
        let server = tokio::spawn(async move {
            let mut active = JoinSet::new();
            let mut connected = true;
            loop {
                tokio::select! {
                    command=commands.recv()=>{let Some((state,ack))=command else{break};connected=state;
                        if !connected{active.shutdown().await;}let _=ack.send(());}
                    accepted=listener.accept()=>{let Ok((mut stream,_))=accepted else{break};
                        if connected{let target=target.clone();active.spawn(async move{if let Ok(mut peer)=TcpStream::connect(target).await{let _=tokio::io::copy_bidirectional(&mut stream,&mut peer).await;}});}}
                    Some(_) = active.join_next(), if !active.is_empty()=>{}
                }
            }
        });
        Ok(Self {
            url: url.into(),
            control,
            server,
        })
    }
    async fn online(&self, enabled: bool) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.control.send((enabled, tx)).await?;
        rx.await?;
        Ok(())
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.server.abort();
    }
}

db_case!(remote_room_and_environment_isolation, SETUP, |db| {
    let url = redis_url()?;
    let key = format!("erp469-test:{}", uuid::Uuid::new_v4());
    let source = Node::start(db, url.as_str(), &key, 31).await?;
    let mut destination = Node::start(db, url.as_str(), &key, 31).await?;
    let mut room = Node::start(db, url.as_str(), &key, 32).await?;
    let mut environment = Node::start(db, url.as_str(), &format!("{key}:isolated"), 31).await?;
    let data = json!({"id":12,"assigneeIds":[7]});
    source.service.board(31, "task:updated", &data).await;
    assert_eq!(
        destination.event("task:updated").await?,
        json!(["task:updated", data])
    );
    let (r, e) = tokio::join!(
        timeout(Duration::from_millis(100), room.event("task:updated")),
        timeout(
            Duration::from_millis(100),
            environment.event("task:updated")
        )
    );
    assert!(r.is_err() && e.is_err());
    for node in [source, destination, room, environment] {
        node.close().await?;
    }
});
db_case!(resync_then_resume_delivery, SETUP, |db| {
    let url = redis_url()?;
    let key = format!("erp469-test:{}", uuid::Uuid::new_v4());
    let link = Link::start(&url).await?;
    let source = Node::start(db, url.as_str(), &key, 31).await?;
    let mut destination = Node::start(db, &link.url, &key, 31).await?;
    link.online(false).await?;
    sleep(Duration::from_millis(200)).await;
    link.online(true).await?;
    assert_eq!(
        destination.event("board:resync").await?,
        json!(["board:resync"])
    );
    source
        .service
        .board(31, "task:updated", &json!({"id":13}))
        .await;
    assert_eq!(
        destination.event("task:updated").await?,
        json!(["task:updated", {"id":13}])
    );
    source.close().await?;
    destination.close().await?;
});
db_case!(shutdown_while_disconnected, SETUP, |db| {
    let url = redis_url()?;
    let link = Link::start(&url).await?;
    let key = format!("erp469-test:{}", uuid::Uuid::new_v4());
    let destination = Node::start(db, &link.url, &key, 31).await?;
    link.online(false).await?;
    destination.close().await?;
});
