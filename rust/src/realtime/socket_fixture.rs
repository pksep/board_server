use super::*;
use anyhow::{Context, Result, ensure};
use axum::Router;
use futures_util::SinkExt;
use jsonwebtoken::{EncodingKey, Header};
use sha2::{Digest, Sha256};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};
const KEY: &str = "temporary-board-session-key-for-tests";
pub(crate) fn legacy() -> Auth {
    Auth::isolated(None, None, KEY)
}
pub(crate) fn board_cookie(id: i32, erp: &str) -> String {
    jsonwebtoken::encode(
        &Header::default(),
        &json!({"id":id,"erpTokenHash":format!("{:x}",Sha256::digest(erp))}),
        &EncodingKey::from_secret(KEY.as_bytes()),
    )
    .unwrap()
}
pub(crate) struct Host {
    pub(crate) rt: Realtime,
    base: String,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}
impl Host {
    pub(crate) async fn start(rt: Realtime, layer: SocketIoLayer) -> Result<Self> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!(
            "ws://{}/socket.io/?EIO=4&transport=websocket",
            tcp.local_addr()?
        );
        let task = tokio::spawn(async move { axum::serve(tcp, Router::new().layer(layer)).await });
        Ok(Self { rt, base, task })
    }
    pub(crate) async fn socket(&self, cookie: &str) -> Result<Wire> {
        let mut req = self.base.as_str().into_client_request()?;
        if !cookie.is_empty() {
            req.headers_mut().insert("cookie", cookie.parse()?);
        }
        let (mut s, _) = tokio_tungstenite::connect_async(req).await?;
        ensure!(
            s.next()
                .await
                .context("closed during opening")??
                .to_text()?
                .starts_with('0')
        );
        s.send(Message::text("40/board,")).await?;
        Ok(Wire(s))
    }
    pub(crate) async fn ready_user(&self, id: i32) -> Result<Wire> {
        let token = format!("user-{id}");
        let mut w = self
            .socket(&format!(
                "access_token={token}; board_token={}",
                board_cookie(id, &token)
            ))
            .await?;
        w.expect("activity:ready").await?;
        Ok(w)
    }
    pub(crate) async fn close(self) {
        self.rt.close().await;
        self.task.abort();
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.rt.stop.send_replace(true);
        self.task.abort();
    }
}
pub(crate) struct Wire(WebSocketStream<MaybeTlsStream<TcpStream>>);
impl Wire {
    pub(crate) async fn send(&mut self, event: &str, body: Value) -> Result<()> {
        self.0
            .send(Message::text(format!("42/board,{}", json!([event, body]))))
            .await?;
        Ok(())
    }
    pub(crate) async fn next(&mut self) -> Result<Option<Value>> {
        timeout(Duration::from_secs(5), async {
            while let Some(msg) = self.0.next().await {
                let m = msg?;
                if m.is_close() {
                    return Ok(None);
                }
                if !m.is_text() {
                    continue;
                }
                let wire = m.to_text()?;
                if wire == "2" {
                    self.0.send(Message::text("3")).await?;
                }
                if wire.starts_with("41/board,") {
                    return Ok(None);
                }
                if let Some(e) = wire.strip_prefix("42/board,") {
                    return Ok(Some(serde_json::from_str(e)?));
                }
            }
            Ok(None)
        })
        .await?
    }
    pub(crate) async fn expect(&mut self, name: &str) -> Result<Value> {
        let e = self.next().await?.context("disconnected")?;
        ensure!(e[0] == name, "expected {name}, got {e}");
        Ok(e)
    }
    pub(crate) async fn drained(&mut self, board: i32) -> Result<Vec<Value>> {
        self.send("board:join", json!({"boardId":board})).await?;
        let mut v = vec![];
        loop {
            let e = self.next().await?.context("closed before join")?;
            if e[0] == "board:joined" {
                return Ok(v);
            }
            v.push(e);
        }
    }
}
