use super::TestDb;
use anyhow::{Context, Result};
use reqwest::{Client, Method};
use serde_json::{Value, json};

pub async fn check(f: &TestDb, http: &Client, base: &str, token: &str) -> Result<()> {
    let req = |m, p: &str| {
        http.request(m, format!("{base}{p}"))
            .bearer_auth(token)
            .header("origin", "https://board.test")
    };
    sqlx::query(r#"INSERT INTO board_columns(id,title,board_id,"createdAt","updatedAt") VALUES(330,'Next',20,now(),now())"#).execute(&f.db).await?;
    sqlx::query(r#"UPDATE tasks SET controller_ids=ARRAY[2],responsible_ids='{}' WHERE id=50"#)
        .execute(&f.db)
        .await?;
    sqlx::query("DELETE FROM task_assignees WHERE task_id=50 AND user_id=1")
        .execute(&f.db)
        .await?;
    sqlx::query("UPDATE tasks SET start_date=TIMESTAMPTZ '2026-01-01 00:00:00.123456+00', start_date_revision=12 WHERE id=50").execute(&f.db).await?;
    let task = req(Method::PUT, "/api/tasks/50")
        .json(&json!({"priority":"urgent","timeNormMinutes":33}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(task["priority"], "urgent");
    let precise: bool = sqlx::query_scalar("SELECT start_date=TIMESTAMPTZ '2026-01-01 00:00:00.123456+00' AND start_date_revision=12 FROM tasks WHERE id=50").fetch_one(&f.db).await?;
    assert!(
        precise,
        "editing an attribute changed the stored start date"
    );
    assert_eq!(
        req(Method::PUT, "/api/tasks/50")
            .json(&json!({"title":"unapproved"}))
            .send()
            .await?
            .status(),
        403
    );
    sqlx::query("UPDATE projects SET task_permissions=$1 WHERE id=11")
        .bind(json!({"otherMember":{"canEditAttributes":false,"moveToColumnIds":[]}}))
        .execute(&f.db)
        .await?;
    assert_eq!(
        req(Method::PUT, "/api/tasks/50")
            .json(&json!({"priority":"low"}))
            .send()
            .await?
            .status(),
        403
    );
    assert_eq!(
        req(Method::PATCH, "/api/tasks/50/move")
            .json(&json!({"columnId":330,"order":1}))
            .send()
            .await?
            .status(),
        403
    );
    sqlx::query("UPDATE projects SET task_permissions=NULL WHERE id=11")
        .execute(&f.db)
        .await?;
    let create = || {
        req(Method::POST, "/api/columns/30/tasks")
            .json(&json!({"title":"New","assigneeIds":[2],"responsibleIds":[2]}))
            .send()
    };
    let (a, b) = tokio::join!(create(), create());
    let a = a?.error_for_status()?.json::<Value>().await?;
    let b = b?.error_for_status()?.json::<Value>().await?;
    assert_ne!(a["taskNumber"], b["taskNumber"]);
    let root = a["id"].as_i64().context("created ID")?;
    let root_url = format!("/api/tasks/{root}");
    let child = req(Method::POST, &format!("{root_url}/subtasks"))
        .json(&json!({"title":"Child"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let child_url = format!("/api/tasks/{}", child["id"]);
    let moved = req(Method::PATCH, &format!("{child_url}/move"))
        .json(&json!({"columnId":330,"order":0}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(moved["columnId"], 330);
    assert_eq!(moved["parentTaskId"], root);
    let detached = req(Method::PUT, &child_url)
        .json(&json!({"parentTaskId":null}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(detached["columnId"], 30);
    assert!(detached["parentTaskId"].is_null());
    req(Method::PUT, &child_url)
        .json(&json!({"parentTaskId":root}))
        .send()
        .await?
        .error_for_status()?;
    req(Method::DELETE, &root_url)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        req(Method::POST, &format!("{child_url}/restore"))
            .send()
            .await?
            .status(),
        400
    );
    let restored = req(Method::POST, &format!("{root_url}/restore"))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(restored["subtasks"][0]["id"], child["id"]);
    let dest_project = req(Method::POST, "/api/projects")
        .json(&json!({"title":"Move destination","prefix":"DEST","membersIds":[2]}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let dest_board = req(
        Method::POST,
        &format!("/api/projects/{}/boards", dest_project["id"]),
    )
    .json(&json!({"title":"Target board"}))
    .send()
    .await?
    .error_for_status()?
    .json::<Value>()
    .await?;
    let dest = req(
        Method::POST,
        &format!("/api/boards/{}/columns", dest_board["id"]),
    )
    .json(&json!({"title":"Target column"}))
    .send()
    .await?
    .error_for_status()?
    .json::<Value>()
    .await?;
    let moved = req(Method::PATCH, &format!("{root_url}/move"))
        .json(&json!({"columnId":dest["id"],"order":1}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(moved["columnId"], dest["id"]);
    let child_after = req(Method::GET, &child_url)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(child_after["columnId"], dest["id"]);
    assert_eq!(child_after["parentTaskId"], root);
    assert_ne!(child_after["taskNumber"], moved["taskNumber"]);
    Ok(())
}
