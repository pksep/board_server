use super::TestDb;
use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use lapin::{BasicProperties, options::*, types::FieldTable};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{sleep, timeout};

pub async fn exercise(f: &TestDb, http: &Client, base: &str, token: &str) -> Result<()> {
    let req = |method, path: &str| {
        http.request(method, format!("{base}{path}"))
            .header("origin", "https://board.test")
            .bearer_auth(token)
            .timeout(Duration::from_secs(7))
    };
    let new = req(Method::POST, "/api/users")
        .json(&json!({"serviceNumber":"T99","initial":"Demo","login":"demo"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let id = new["id"].as_i64().context("user id")?;
    let changed = req(Method::POST, "/api/users/update")
        .json(&json!({"id":id,"serviceNumber":"T99","login":"edited","initial":"Demo"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(changed["login"] == "edited");
    ensure!(
        req(Method::POST, "/api/users/tabel/unique")
            .json(&json!({"serviceNumber":"t99"}))
            .send()
            .await?
            .json::<Value>()
            .await?
            == id
    );
    let page = req(Method::POST, "/api/users/pagination/all")
        .json(&json!({"page":1,"ban":false,"light":true,"searchSring":"T99"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(page["rows"][0]["id"] == id && page["count"] == 1);
    req(Method::POST, "/api/users/ban")
        .json(&json!({"userId":id}))
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        req(Method::GET, &format!("/api/users/{id}"))
            .send()
            .await?
            .json::<Value>()
            .await?["ban"]
            == true
    );
    let list = req(Method::GET, "/api/users/list")
        .send()
        .await?
        .error_for_status()?
        .json::<Vec<Value>>()
        .await?;
    ensure!(!list.iter().any(|v| v["id"] == id));

    let project = req(Method::POST, "/api/projects")
        .json(&json!({"prefix":"qaX","title":"Team","membersIds":[2]}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let project_id = project["id"].as_i64().context("project id")?;
    let url = format!("/api/projects/{project_id}");
    let rules = json!({"createUserIds":[2],"otherMember":{"canEditAttributes":false}});
    let saved=req(Method::PUT,&url).json(&json!({"taskPermissions":rules,"showInProduction":true,"taskAttributeDefinitions":[{"id":"cost","name":" Cost ","type":"number"}]})).send().await?.error_for_status()?.json::<Value>().await?;
    ensure!(
        saved["taskPermissions"] == rules && saved["taskAttributeDefinitions"][0]["name"] == "Cost"
    );
    ensure!(
        req(Method::PUT, &url)
            .json(&json!({"productionInProgressColumnIds":[30]}))
            .send()
            .await?
            .status()
            == 400
    );
    let removed = req(Method::PUT, &url)
        .json(&json!({"membersIds":[]}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(removed["taskPermissions"]["createUserIds"] == json!([]));

    let ch = &f.channel;
    let publish = |key: &'static str, body: Value| async move {
        ch.basic_publish(
            "erp".into(),
            key.into(),
            BasicPublishOptions::default(),
            &serde_json::to_vec(&body)?,
            BasicProperties::default(),
        )
        .await?
        .await?;
        Ok::<_, anyhow::Error>(())
    };
    publish("user.create",json!({"pattern":"user.create","data":{"entity":{"id":818,"initial":"Created","login":"erp","tabel":"T818"}}})).await?;
    publish("user.ban", json!({"entity":{"id":818,"ban":"invalid"}})).await?;
    publish("user.change",json!({"entity":{"id":818,"changedFields":[{"fieldName":"initial","currentValue":"Changed"}]}})).await?;
    publish("user.ban", json!({"entity":{"id":818,"banned":true}})).await?;
    timeout(Duration::from_secs(4), async {
        loop {
            let row: Option<(String, bool)> =
                sqlx::query_as("SELECT initial,ban FROM users WHERE erp_id='818'")
                    .fetch_optional(&f.db)
                    .await?;
            if row == Some(("Changed".to_owned(), true)) {
                return Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;

    let preferences = f.listener("board.notifications.preferences").await?;
    let replies = f.listener("qa.responses").await?;
    let mut consumer = ch
        .basic_consume(
            preferences.name().clone(),
            "".into(),
            BasicConsumeOptions {
                no_ack: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    let channel = ch.clone();
    let responder = tokio::spawn(async move {
        for enabled in [false, true] {
            let message = consumer.next().await.context("preference request")??;
            let payload: Value = serde_json::from_slice(&message.data)?;
            ensure!(payload["userId"] == 42);
            let props = BasicProperties::default()
                .with_correlation_id(message.properties.correlation_id().clone().unwrap());
            channel
                .basic_publish(
                    "".into(),
                    message.properties.reply_to().clone().unwrap(),
                    BasicPublishOptions::default(),
                    if enabled {
                        br#"{"commented":"2020-01-01T00:00:00Z"}"#
                    } else {
                        b"{}"
                    },
                    props,
                )
                .await?
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    sqlx::query("UPDATE tasks SET responsible_ids=ARRAY[1] WHERE id=50")
        .execute(&f.db)
        .await?;
    let mut replies_consumer = ch
        .basic_consume(
            replies.name().clone(),
            "".into(),
            BasicConsumeOptions {
                no_ack: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    for _ in 0..2 {
        ch.basic_publish("erp".into(),"board.task-comment.created".into(),BasicPublishOptions::default(),
            br#"{"commentId":"comment-1","taskId":50,"authorErpId":123,"createdAt":"2026-12-02T09:00:00Z"}"#,
            BasicProperties::default().with_reply_to(replies.name().clone())).await?.await?;
        let reply = timeout(Duration::from_secs(4), replies_consumer.next())
            .await?
            .context("comment reply")??;
        ensure!(serde_json::from_slice::<Value>(&reply.data)? == true);
    }
    for enabled in [false, true] {
        let feed = req(Method::GET, "/api/activity/task-feed?scope=notifications")
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        ensure!(feed["items"].as_array().context("items")?.len() == usize::from(enabled));
    }
    responder.await??;
    let counts = req(Method::GET, "/api/activity/task-feed/counts")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    ensure!(counts["total"] == 1);
    req(Method::PATCH, "/api/activity/task-feed/read")
        .json(&json!({"taskId":50}))
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        req(Method::GET, "/api/activity/task-feed/counts")
            .send()
            .await?
            .json::<Value>()
            .await?["total"]
            == 0
    );
    Ok(())
}
