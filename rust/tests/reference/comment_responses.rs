//! tasks-comments.controller.spec.ts. Test all six public read routes with a real counter response.
use super::upstream::{Call, Reply};
use super::*;
const SETUP: &str = r#"
INSERT INTO users(id,erp_id,login,initial,service_number,"createdAt","updatedAt") VALUES
(17,'17','Reader','Reader','reader-17',now(),now()),(12,'12','Executor','Executor','executor-12',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(3,'Project','P',17,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(3,12,now(),now());
INSERT INTO boards(id,project_id,title,"createdAt","updatedAt") VALUES(3,3,'Board',now(),now());
INSERT INTO board_columns(id,board_id,title,"createdAt","updatedAt") VALUES(42,3,'Column',now(),now());
INSERT INTO tasks(id,task_number,column_id,created_by_id,title,"order","createdAt","updatedAt") VALUES(7,7,42,17,'Task',2,now(),now());
INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(7,17,now(),now()),(7,12,now(),now());
"#;
fn stub(t: &Case) {
    t.upstream.respond(|c| {
        (c.path == "/api/comments/counters").then(|| {
            Reply::Json(
                200,
                json!(
                    c.body["entityIds"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|id| json!({"entityId":id,"total":4,"unread":0}))
                        .collect::<Vec<_>>()
                ),
            )
        })
    });
}
fn calls(t: &Case) -> Vec<Call> {
    t.upstream
        .calls()
        .into_iter()
        .filter(|c| c.path == "/api/comments/counters")
        .collect()
}
async fn read(t: &Case, path: &str) -> Result<Value> {
    stub(t);
    let body = t
        .request(Some("qa.reader.token"), Method::GET, path, None, 200)
        .await?;
    let counter = calls(t);
    assert_eq!(counter.len(), 1);
    assert_eq!(
        counter[0].body,
        json!({"entityType":"tasks","entityIds":[7],"markRead":false,"totalsOnly":true})
    );
    assert_eq!(
        counter[0].headers["authorization"],
        "Bearer qa.reader.token"
    );
    assert!(body.to_string().contains(r#""commentsCount":4"#));
    Ok(body)
}
fn card(value: &Value) {
    assert_eq!(value["id"], 7);
    assert_eq!(value["commentsCount"], 4);
}
reference_test!(board, SETUP, |t| {
    let body = read(t, "/boards/3/tasks").await?;
    card(&body[0]);
});
reference_test!(column, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,title,"order","createdAt","updatedAt")
    SELECT 20+n,20+n,42,17,'Other',n,now(),now() FROM generate_series(0,9)n WHERE n<>2"#).await?;
    let p = read(t, "/columns/42/tasks?limit=1&offset=2").await?;
    card(&p["items"][0]);
    assert_eq!(p["total"], 10);
    assert_eq!(p["limit"], 1);
    assert_eq!(p["offset"], 2);
    assert_eq!(p["hasMore"], true);
});
reference_test!(detail, SETUP, |t| {
    card(&read(t, "/tasks/7").await?);
});
reference_test!(subtasks, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,title,"createdAt","updatedAt") VALUES(8,8,42,17,'Parent',now(),now());
        UPDATE tasks SET parent_task_id=8 WHERE id=7"#).await?;
    card(&read(t, "/tasks/8/subtasks").await?[0]);
});
reference_test!(personal, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,title,"createdAt","updatedAt") VALUES(8,8,42,17,'Other',now(),now());
        INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(8,17,now(),now())"#).await?;
    let p = read(t, "/tasks/personal?scope=assigned&limit=1").await?;
    card(&p["items"][0]["task"]);
    assert_eq!(p["items"][0]["projectId"], 3);
    assert_eq!(p["items"][0]["projectPrefix"], "P");
    assert_eq!(p["offset"], 1);
    assert_eq!(p["hasMore"], true);
});
reference_test!(executor, SETUP, |t| {
    card(&read(t, "/tasks/by-executor?erpUserId=12").await?["items"][0]["task"]);
});
reference_test!(access_checked_before_metadata, SETUP, |t| {
    stub(t);
    t.sql("UPDATE projects SET created_by_id=12").await?;
    t.request(Some("qa.reader.token"), Method::GET, "/tasks/7", None, 404)
        .await?;
    assert!(calls(t).is_empty());
});
reference_test!(legacy_unpaginated_column, SETUP, |t| {
    let r = read(t, "/columns/42/tasks").await?;
    assert_eq!(r.as_array().unwrap().len(), 1);
    card(&r[0]);
});
