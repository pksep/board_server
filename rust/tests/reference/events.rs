use super::*;
use anyhow::bail;
use std::time::Duration;

/// The join acknowledgement orders all previously emitted packets on this connection.
pub(super) struct BoardEvents<'a> {
    case: &'a Case,
    url: String,
    token: &'a str,
    board: i32,
}

impl<'a> BoardEvents<'a> {
    pub async fn listen(case: &'a Case, token: &'a str, board: i32) -> Result<Self> {
        let base = format!(
            "{}/api/socket.io/?EIO=4&transport=polling",
            case.server.address
        );
        let open = case
            .http
            .get(&base)
            .header("origin", "https://board.test")
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let data: Value = serde_json::from_str(open.strip_prefix('0').context("open packet")?)?;
        let sid = data["sid"].as_str().context("socket session ID")?;
        let s = Self {
            case,
            url: format!("{base}&sid={sid}"),
            token,
            board,
        };
        s.send("40/board,").await?;
        s.until("activity:ready").await?;
        s.events().await?;
        Ok(s)
    }
    async fn send(&self, packet: &str) -> Result<()> {
        self.case
            .http
            .post(&self.url)
            .header("origin", "https://board.test")
            .bearer_auth(self.token)
            .header("content-type", "text/plain;charset=UTF-8")
            .body(packet.to_owned())
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
    async fn until(&self, marker: &str) -> Result<Vec<Value>> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut seen = vec![];
            loop {
                let wire = self
                    .case
                    .http
                    .get(&self.url)
                    .header("origin", "https://board.test")
                    .bearer_auth(self.token)
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?;
                for packet in wire.split('\u{1e}') {
                    if let Some(body) = packet.strip_prefix("42/board,") {
                        let event: Value = serde_json::from_str(body)?;
                        if event[0] == marker {
                            return Ok(seen);
                        }
                        if event[0] == "error" {
                            bail!("socket error: {event}")
                        }
                        seen.push(event);
                    }
                }
            }
        })
        .await?
    }
    pub async fn events(&self) -> Result<Vec<Value>> {
        self.send(&format!(
            "42/board,{}",
            json!(["board:join",{"boardId":self.board}])
        ))
        .await?;
        self.until("board:joined").await
    }
}
