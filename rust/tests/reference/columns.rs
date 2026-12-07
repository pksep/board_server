//! columns/tests/column-status.integration.spec.ts.
use super::events::BoardEvents;
use super::*;
const SETUP: &str = include_str!("columns.sql");
const OWNER: &str = "qa.column-owner.token";
const OUTSIDER: &str = "qa.column-outsider.token";
const BOARD: &str = "/boards/1/columns";
const COLUMN: &str = "/columns/1";

reference_test!(
    column_read_while_project_counter_is_being_updated,
    SETUP,
    |t| {
        let mut writer = t.db.begin().await?;
        sqlx::query("UPDATE projects SET task_counter=task_counter+1 WHERE id=1")
            .execute(&mut *writer)
            .await?;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let path = "/columns/1/tasks?limit=50";
            let page = t.request(Some(OWNER), Method::GET, path, None, 200).await?;
            assert_eq!(page["total"], 0);
            t.request(Some(OUTSIDER), Method::GET, path, None, 404)
                .await?;
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        writer.commit().await?;
    }
);

async fn call(
    t: &Case,
    user: &str,
    method: Method,
    path: &str,
    body: Value,
    status: u16,
) -> Result<Value> {
    t.request(Some(user), method, path, Some(&body), status)
        .await
}
async fn update(t: &Case, body: Value, status: u16) -> Result<Value> {
    call(t, OWNER, Method::PUT, COLUMN, body, status).await
}
async fn create(t: &Case, body: Value, status: u16) -> Result<Value> {
    call(t, OWNER, Method::POST, BOARD, body, status).await
}
async fn column(t: &Case) -> Result<Value> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(c) FROM board_columns c WHERE id=1")
            .fetch_one(&t.db)
            .await?,
    )
}
fn emitted<'a>(all: &'a [Value], key: &str) -> Vec<&'a Value> {
    all.iter().filter(|v| v[0] == key).map(|v| &v[1]).collect()
}

reference_test!(default_status_event_and_reload, SETUP, |t| {
    let s = BoardEvents::listen(t, OWNER, 1).await?;
    let created = create(t, json!({"title":"New column"}), 201).await?;
    assert_eq!(created.get("status"), Some(&Value::Null));
    assert_eq!(created["movePermission"], "any_actions");
    let cols = t
        .request(Some(OWNER), Method::GET, BOARD, None, 200)
        .await?;
    assert_eq!(
        cols.as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == created["id"])
            .unwrap()
            .get("status"),
        Some(&Value::Null)
    );
    assert_eq!(
        emitted(&s.events().await?, "column:created")[0].get("status"),
        Some(&Value::Null)
    );
});
macro_rules! status {($name:ident,$value:literal)=>{reference_test!($name,SETUP,|t|{
    let s=BoardEvents::listen(t,OWNER,1).await?;let r=update(t,json!({"status":$value}),200).await?;
    assert_eq!(r["title"],"Original column");assert_eq!(r["color"],"#123456");assert_eq!(r["status"],$value);
    assert_eq!(column(t).await?["status"],$value);assert_eq!(emitted(&s.events().await?,"column:updated")[0]["status"],$value);
});};}
status!(queued, "queued");
status!(in_progress, "in_progress");
status!(completed, "completed");
status!(archived, "archived");
reference_test!(old_review_maps_to_completed, SETUP, |t| {
    assert_eq!(
        create(
            t,
            json!({"title":"Legacy review client","status":"in_review"}),
            201
        )
        .await?["status"],
        "completed"
    );
    assert_eq!(
        update(t, json!({"status":"in_review"}), 200).await?["status"],
        "completed"
    );
    assert_eq!(column(t).await?["status"], "completed");
});
reference_test!(explicit_null_clears_status, SETUP, |t| {
    t.sql("UPDATE board_columns SET status='in_progress'")
        .await?;
    update(t, json!({"title":"Renamed","color":"#654321"}), 200).await?;
    assert_eq!(column(t).await?["status"], "in_progress");
    update(t, json!({"status":null}), 200).await?;
    let saved = column(t).await?;
    assert_eq!(saved["title"], "Renamed");
    assert_eq!(saved["color"], "#654321");
    assert_eq!(saved.get("status"), Some(&Value::Null));
});
macro_rules! invalid_status {($name:ident,$value:expr)=>{reference_test!($name,SETUP,|t|{
    let s=BoardEvents::listen(t,OWNER,1).await?;
    update(t,json!({"status":$value}),400).await?;assert_eq!(column(t).await?.get("status"),Some(&Value::Null));
    assert!(emitted(&s.events().await?,"column:updated").is_empty());create(t,json!({"title":"Invalid column","status":$value}),400).await?;
});};}
invalid_status!(red_status, "red");
invalid_status!(empty_status, "");
invalid_status!(localized_status, "В Работе");
invalid_status!(numeric_status, 42);
reference_test!(outside_project, SETUP, |t| {
    let s = BoardEvents::listen(t, OWNER, 1).await?;
    call(
        t,
        OUTSIDER,
        Method::PUT,
        COLUMN,
        json!({"status":"completed"}),
        404,
    )
    .await?;
    assert_eq!(column(t).await?.get("status"), Some(&Value::Null));
    assert!(emitted(&s.events().await?, "column:updated").is_empty());
});
async fn copy(t: &Case, title: &str) -> Result<Vec<Value>> {
    let b = call(
        t,
        OWNER,
        Method::POST,
        "/projects/1/boards",
        json!({"title":title,"sourceBoardId":1}),
        201,
    )
    .await?;
    Ok(sqlx::query_scalar(
        r#"SELECT to_jsonb(c) FROM board_columns c WHERE board_id=$1 ORDER BY "order""#,
    )
    .bind(b["id"].as_i64().unwrap())
    .fetch_all(&t.db)
    .await?)
}
reference_test!(copy_selected_and_unset_status, SETUP, |t| {
    t.sql(r#"UPDATE board_columns SET status='queued';INSERT INTO board_columns(board_id,title,"order","createdAt","updatedAt") VALUES(1,'Unset',1,now(),now())"#).await?;
    let cols = copy(t, "Copied board").await?;
    assert_eq!(
        cols.iter().map(|c| &c["status"]).collect::<Vec<_>>(),
        [&json!("queued"), &Value::Null]
    );
    assert_eq!(cols[0]["color"], "#123456");
});
reference_test!(status_migration_preserves_data, SETUP, |t| {
    t.sql(include_str!(
        "../../migrations/20261005120000-add-column-status.down.sql"
    ))
    .await?;
    t.sql(include_str!(
        "../../migrations/20261005120000-add-column-status.up.sql"
    ))
    .await?;
    let c = column(t).await?;
    assert_eq!(c["title"], "Original column");
    assert_eq!(c["color"], "#123456");
    assert_eq!(c["order"], 0);
    assert_eq!(c.get("status"), Some(&Value::Null));
});
macro_rules! permission {($name:ident,$value:literal)=>{reference_test!($name,SETUP,|t|{
    let s=BoardEvents::listen(t,OWNER,1).await?;let r=update(t,json!({"movePermission":$value}),200).await?;
    assert_eq!(r["movePermission"],$value);assert_eq!(r["color"],"#123456");assert_eq!(r.get("status"),Some(&Value::Null));
    assert_eq!(column(t).await?["move_permission"],$value);update(t,json!({"title":"Renamed"}),200).await?;
    assert_eq!(column(t).await?["move_permission"],$value);assert_eq!(emitted(&s.events().await?,"column:updated")[0]["movePermission"],$value);
});};}
permission!(any_actions, "any_actions");
permission!(creators_only, "creators_only");
macro_rules! invalid_permission {($name:ident,$value:expr)=>{reference_test!($name,SETUP,|t|{
    let s=BoardEvents::listen(t,OWNER,1).await?;update(t,json!({"movePermission":$value}),400).await?;
    assert_eq!(column(t).await?["move_permission"],"any_actions");create(t,json!({"title":"Invalid","movePermission":$value}),400).await?;
    assert!(emitted(&s.events().await?,"column:updated").is_empty());
});};}
invalid_permission!(null_permission, Value::Null);
invalid_permission!(empty_permission, "");
invalid_permission!(unknown_permission, "invalid");
invalid_permission!(numeric_permission, 42);
invalid_permission!(array_permission, json!([]));

async fn participant(t: &Case) -> Result<()> {
    t.sql(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,2,now(),now())"#).await
}
async fn task(t: &Case, column: i32, creator: i32, parent: Option<i32>) -> Result<i32> {
    Ok(sqlx::query_scalar(r#"INSERT INTO tasks(title,column_id,created_by_id,controller_ids,task_number,"order",start_date,parent_task_id,"createdAt","updatedAt")
        SELECT 'Permission task',$1,$2,ARRAY[$2],count(*)+1,0,'2026-10-13',$3,now(),now() FROM tasks RETURNING id"#)
        .bind(column).bind(creator).bind(parent).fetch_one(&t.db).await?)
}
async fn target(t: &Case, rule: &str) -> Result<i32> {
    Ok(sqlx::query_scalar(r#"INSERT INTO board_columns(board_id,title,"order",move_permission,"createdAt","updatedAt") VALUES(1,'Target',1,$1,now(),now()) RETURNING id"#)
        .bind(rule).fetch_one(&t.db).await?)
}
async fn assign(t: &Case, task: i32, user: i32) -> Result<()> {
    sqlx::query(r#"INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES($1,$2,now(),now())"#).bind(task).bind(user).execute(&t.db).await?;
    Ok(())
}
async fn saved(t: &Case, id: i32) -> Result<Value> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(t) FROM tasks t WHERE id=$1")
            .bind(id)
            .fetch_one(&t.db)
            .await?,
    )
}
async fn movement(t: &Case, who: &str, id: i32, to: i32, order: i32, status: u16) -> Result<()> {
    call(
        t,
        who,
        Method::PATCH,
        &format!("/tasks/{id}/move"),
        json!({"columnId":to,"order":order}),
        status,
    )
    .await?;
    Ok(())
}
async fn history(t: &Case) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM activity_events")
        .fetch_one(&t.db)
        .await?)
}
macro_rules! attributes {($name:ident,$assigned:expr)=>{reference_test!($name,SETUP,|t|{
    participant(t).await?;let task=task(t,1,1,None).await?;let to=target(t,"any_actions").await?;let path=format!("/tasks/{task}");
    if $assigned {assign(t,task,2).await?}
    call(t,OUTSIDER,Method::PUT,&path,json!({"title":"Forbidden field edit"}),403).await?;
    call(t,OUTSIDER,Method::PUT,&path,json!({"dueDate":"2026-10-20T00:00:00Z"}),200).await?;
    call(t,OUTSIDER,Method::PUT,&path,json!({"startDate":"2026-10-14T00:00:00Z"}),200).await?;
    movement(t,OUTSIDER,task,to,0,200).await?;assert_eq!(saved(t,task).await?["column_id"],to);
});};}
attributes!(unassigned_participant, false);
attributes!(assigned_participant, true);
reference_test!(outgoing_rule_for_project_owner, SETUP, |t| {
    participant(t).await?;
    t.sql(r#"UPDATE projects SET task_permissions='{"assignee":{"moveFromColumnIds":[]}}'"#)
        .await?;
    let id = task(t, 1, 2, None).await?;
    assign(t, id, 1).await?;
    let to = target(t, "any_actions").await?;
    let before = history(t).await?;
    let s = BoardEvents::listen(t, OWNER, 1).await?;
    movement(t, OWNER, id, to, 0, 403).await?;
    assert_eq!(saved(t, id).await?["column_id"], 1);
    assert_eq!(history(t).await?, before);
    assert!(emitted(&s.events().await?, "task:moved").is_empty());
    movement(t, OUTSIDER, id, to, 0, 200).await?;
    assert_eq!(saved(t, id).await?["column_id"], to);
});
reference_test!(incoming_and_in_column_order, SETUP, |t| {
    participant(t).await?;
    let id = task(t, 1, 1, None).await?;
    let to = target(t, "creators_only").await?;
    assign(t, id, 2).await?;
    sqlx::query("UPDATE projects SET task_permissions=$1")
        .bind(json!({"assignee":{"moveFromColumnIds":[1],"moveToColumnIds":[to]}}))
        .execute(&t.db)
        .await?;
    movement(t, OUTSIDER, id, to, 0, 200).await?;
    movement(t, OUTSIDER, id, to, 1, 200).await?;
    assert_eq!(saved(t, id).await?["column_id"], to);
});
reference_test!(child_ownership_before_board_move, SETUP, |t| {
    participant(t).await?;
    let root = task(t, 1, 1, None).await?;
    let protected = target(t, "creators_only").await?;
    t.sql(r#"UPDATE projects SET task_permissions='{"otherMember":{"moveFromColumnIds":[1]}}'"#)
        .await?;
    let child = task(t, protected, 2, Some(root)).await?;
    t.sql(r#"INSERT INTO boards(project_id,title,"createdAt","updatedAt") VALUES(1,'Another board',now(),now());
        INSERT INTO board_columns(board_id,title,"createdAt","updatedAt") VALUES(2,'Destination',now(),now())"#).await?;
    let before = history(t).await?;
    let s = BoardEvents::listen(t, OWNER, 1).await?;
    movement(t, OWNER, root, 3, 0, 403).await?;
    assert_eq!(saved(t, root).await?["column_id"], 1);
    assert_eq!(saved(t, child).await?["column_id"], protected);
    assert_eq!(history(t).await?, before);
    assert!(emitted(&s.events().await?, "task:relocated").is_empty());
});
reference_test!(detach_requires_move_permission, SETUP, |t| {
    participant(t).await?;
    t.sql("UPDATE board_columns SET move_permission='creators_only'")
        .await?;
    let to = target(t, "any_actions").await?;
    let parent = task(t, to, 1, None).await?;
    let child = task(t, 1, 2, Some(parent)).await?;
    let path = format!("/tasks/{child}");
    call(
        t,
        OWNER,
        Method::PUT,
        &path,
        json!({"parentTaskId":null,"title":"Should not save"}),
        403,
    )
    .await?;
    let row = saved(t, child).await?;
    assert_eq!(row["column_id"], 1);
    assert_eq!(row["parent_task_id"], parent);
    assert_eq!(row["title"], "Permission task");
    call(
        t,
        OUTSIDER,
        Method::PUT,
        &path,
        json!({"parentTaskId":null}),
        200,
    )
    .await?;
    let row = saved(t, child).await?;
    assert_eq!(row["column_id"], to);
    assert!(row["parent_task_id"].is_null());
});
reference_test!(outgoing_rule_allows_title_edit, SETUP, |t| {
    participant(t).await?;
    t.sql("UPDATE board_columns SET move_permission='creators_only'")
        .await?;
    let id = task(t, 1, 2, None).await?;
    call(
        t,
        OUTSIDER,
        Method::PUT,
        &format!("/tasks/{id}"),
        json!({"title":"Allowed edit"}),
        200,
    )
    .await?;
    let row = saved(t, id).await?;
    assert_eq!(row["title"], "Allowed edit");
    assert_eq!(row["column_id"], 1);
});
reference_test!(copy_outgoing_rule, SETUP, |t| {
    t.sql("UPDATE board_columns SET move_permission='creators_only'")
        .await?;
    assert_eq!(
        copy(t, "Copy rule").await?[0]["move_permission"],
        "creators_only"
    );
});
