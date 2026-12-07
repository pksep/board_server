use anyhow::{Context, Result, ensure};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::time::Duration;

pub async fn check(http: &Client, base: &str, token: &str) -> Result<()> {
    let request = |method, path: &str| {
        http.request(method, format!("{base}{path}"))
            .header("origin", "https://board.test")
            .bearer_auth(token)
            .timeout(Duration::from_secs(5))
    };
    let handshake = request(Method::GET, "/api/socket.io/?EIO=4&transport=polling")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let open: Value = serde_json::from_str(
        handshake
            .strip_prefix('0')
            .context("Engine.IO open packet")?,
    )?;
    let sid = open["sid"].as_str().context("Engine.IO session")?;
    let path = format!("/api/socket.io/?EIO=4&transport=polling&sid={sid}");
    let send = |packet: String| {
        request(Method::POST, &path)
            .header("content-type", "text/plain;charset=UTF-8")
            .body(packet)
            .send()
    };
    let poll = |event: &'static str| {
        let read = &request;
        let path = &path;
        async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let wire = read(Method::GET, path)
                        .send()
                        .await?
                        .error_for_status()?
                        .text()
                        .await?;
                    for packet in wire.split('\u{1e}') {
                        if let Some(data) = packet.strip_prefix("42/board,") {
                            let data: Value = serde_json::from_str(data)?;
                            if data[0] == event {
                                return Ok::<_, anyhow::Error>(data[1].clone());
                            }
                        }
                    }
                }
            })
            .await?
        }
    };
    send("40/board,".into()).await?.error_for_status()?;
    poll("activity:ready").await?;
    send(r#"42/board,["project:join",{"projectId":13}]"#.into())
        .await?
        .error_for_status()?;
    poll("error").await?;
    send(r#"42/board,["board:join",{"boardId":20}]"#.into())
        .await?
        .error_for_status()?;
    ensure!(poll("board:joined").await?["boardId"] == 20);
    send(r#"42/board,["project:join",{"projectId":11}]"#.into())
        .await?
        .error_for_status()?;
    poll("project:joined").await?;
    let col = request(Method::POST, "/api/boards/20/columns")
        .json(&json!({"title":"Review","status":"in_review"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let id = col["id"].as_i64().context("column id")?;
    ensure!(col["status"] == "completed" && poll("column:created").await? == col);
    request(Method::PUT, &format!("/api/columns/{id}"))
        .json(&json!({"color":"blue"}))
        .send()
        .await?
        .error_for_status()?;
    ensure!(poll("column:updated").await?["color"] == "blue");
    request(Method::PATCH, "/api/boards/20/columns/reorder")
        .json(&json!({"ids":[id,30]}))
        .send()
        .await?
        .error_for_status()?;
    ensure!(poll("column:reordered").await?["ids"] == json!([id, 30]));
    let new = request(Method::POST, "/api/projects/11/boards")
        .json(&json!({"title":"Copy","sourceBoardId":20}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let board = new["id"].as_i64().context("board id")?;
    let board_url = format!("/api/boards/{board}");
    let copy = request(Method::GET, &board_url)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(copy["columns"].as_array().is_some_and(|v| v.len() == 2));
    let change = request(Method::PUT, &board_url)
        .json(&json!({"membersIds":[],"endDate":"2026-12-01"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(change["membersIds"] == json!([]));
    request(Method::PATCH, "/api/projects/11/boards/reorder")
        .json(&json!({"ids":[board,20]}))
        .send()
        .await?
        .error_for_status()?;
    ensure!(poll("board:reordered").await?["ids"] == json!([board, 20]));
    request(Method::DELETE, &board_url)
        .send()
        .await?
        .error_for_status()?;
    let archive = request(Method::GET, "/api/projects/11/boards?archive=archived")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(archive[0]["id"] == board);
    request(Method::POST, &format!("{board_url}/restore"))
        .send()
        .await?
        .error_for_status()?;
    request(Method::DELETE, &format!("/api/columns/{id}"))
        .send()
        .await?
        .error_for_status()?;
    ensure!(poll("column:deleted").await?["id"] == id);
    send(r#"42/board,["board:leave",{"boardId":20}]"#.into())
        .await?
        .error_for_status()?;
    poll("board:left").await?;
    send("41/board,".into()).await?.error_for_status()?;
    Ok(())
}
