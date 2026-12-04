use super::*;
use futures_util::StreamExt;
use lapin::{BasicProperties, options::*, types::FieldTable};
use std::sync::{Arc, Mutex};
struct Preferences {
    current: Arc<Mutex<Value>>,
    requests: Arc<Mutex<Vec<Value>>>,
    job: tokio::task::JoinHandle<anyhow::Result<()>>,
}
impl Drop for Preferences {
    fn drop(&mut self) {
        self.job.abort();
    }
}
impl Preferences {
    async fn listen(t: &Case) -> Result<Self> {
        let ch = t.channel.clone();
        let q = ch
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
        ch.queue_bind(
            q.name().clone(),
            "erp".into(),
            "board.notifications.preferences".into(),
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await?;
        let mut incoming = ch
            .basic_consume(
                q.name().clone(),
                "".into(),
                BasicConsumeOptions {
                    no_ack: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await?;
        let current = Arc::new(Mutex::new(json!({})));
        let replies = current.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = requests.clone();
        let job = tokio::spawn(async move {
            while let Some(d) = incoming.next().await {
                let msg = d?;
                received
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(&msg.data)?);
                let props = BasicProperties::default().with_correlation_id(
                    msg.properties
                        .correlation_id()
                        .clone()
                        .context("missing correlation")?,
                );
                let data = serde_json::to_vec(&*replies.lock().unwrap())?;
                ch.basic_publish(
                    "".into(),
                    msg.properties.reply_to().clone().context("reply address")?,
                    BasicPublishOptions::default(),
                    &data,
                    props,
                )
                .await?
                .await?;
            }
            Ok(())
        });
        Ok(Self {
            current,
            requests,
            job,
        })
    }
    fn set(&self, settings: Value) {
        *self.current.lock().unwrap() = settings;
    }
}
async fn kinds(t: &Case, user: &str) -> Result<Vec<Value>> {
    Ok(items(&feed(t, user, "?scope=notifications").await?)
        .iter()
        .map(|r| r["notificationKind"].clone())
        .collect())
}
reference_test!(
    settings_responsible_access_and_comment_redelivery,
    SETUP,
    |t| {
        seed(t).await?;
        let p = Preferences::listen(t).await?;
        edit(t, OWNER, json!({"responsibleIds":[3]})).await?;
        assert!(kinds(t, SECOND).await?.is_empty());
        let since = "2020-01-01T00:00:00Z";
        p.set(json!({"assigned":since,"moved":since,"commented":since}));
        assert_eq!(kinds(t, SECOND).await?, [json!("assigned")]);
        assert!(
            p.requests
                .lock()
                .unwrap()
                .contains(&json!({"userId":98302}))
        );
        assert!(kinds(t, FIRST).await?.is_empty());
        move_to(t, 2).await?;
        let event = "board.task-comment.created";
        let msg = json!({"taskId":1,"commentId":"comment-1","authorErpId":98300,"createdAt":chrono::Utc::now().to_rfc3339()});
        let (a, b) = tokio::try_join!(t.rpc(event, &msg), t.rpc(event, &msg))?;
        assert_eq!((a, b), (json!(true), json!(true)));
        let mut own = msg.clone();
        own["commentId"] = json!("own-comment");
        own["authorErpId"] = json!(98302);
        assert_eq!(t.rpc(event, &own).await?, true);
        assert_eq!(
            kinds(t, SECOND).await?,
            [json!("commented"), json!("moved"), json!("assigned")]
        );
        p.set(json!({"moved":since,"commented":"2099-01-01T00:00:00Z"}));
        assert_eq!(kinds(t, SECOND).await?, [json!("moved")]);
        t.sql("DELETE FROM project_members WHERE project_id=1 AND user_id=3")
            .await?;
        assert!(kinds(t, SECOND).await?.is_empty());
    }
);
