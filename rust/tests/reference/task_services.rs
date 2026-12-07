use super::events::BoardEvents;
use super::*;
const OWNER: &str = "qa.service.token";
const SETUP: &str = r#"
INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") SELECT n,
 CASE WHEN n=7 THEN 'Admin.A.A' ELSE 'User '||n END,CASE WHEN n=7 THEN 'Администратор' ELSE 'User '||n END,'service-'||n,now(),now() FROM unnest(ARRAY[2,3,7,8]) n;
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(30,'Project','SER',7,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") SELECT 30,id,now(),now() FROM users;
INSERT INTO boards(id,project_id,title,"createdAt","updatedAt") VALUES(20,30,'Board',now(),now());
INSERT INTO board_columns(id,board_id,title,"createdAt","updatedAt") VALUES(10,20,'Column',now(),now()),(11,20,'Another column',now(),now());
INSERT INTO tasks(id,task_number,title,column_id,created_by_id,"order","createdAt","updatedAt") VALUES(42,12,'Листовая задача',10,7,2,now(),now());
"#;
async fn call(t: &Case, m: Method, path: &str, data: Option<&Value>, status: u16) -> Result<Value> {
    t.request(Some(OWNER), m, path, data, status).await
}
async fn snapshot(t: &Case) -> Result<Vec<Value>> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(t) FROM tasks t ORDER BY id")
            .fetch_all(&t.db)
            .await?,
    )
}
async fn parents(t: &Case) -> Result<()> {
    t.sql(r#"INSERT INTO tasks(id,task_number,title,column_id,created_by_id,"order","createdAt","updatedAt") VALUES(8,4,'Новый родитель',11,7,1,now(),now()),(43,13,'Оставшаяся задача',10,7,3,now(),now())"#).await
}
reference_test!(attach_leaf_to_parent, SETUP, |t| {
    parents(t).await?;
    let r = call(
        t,
        Method::PUT,
        "/tasks/42",
        Some(&json!({"parentTaskId":8})),
        200,
    )
    .await?;
    assert_eq!(r["parentTaskId"], 8);
    assert_eq!(r["order"], 0);
    let rows = snapshot(t).await?;
    assert_eq!(rows[1]["parent_task_id"], 8);
    assert_eq!(rows[2]["order"], 0);
});
reference_test!(cannot_reparent_task_with_children, SETUP, |t| {
    parents(t).await?;
    t.sql(r#"INSERT INTO tasks(id,task_number,title,column_id,created_by_id,parent_task_id,"createdAt","updatedAt") VALUES(99,14,'Child',10,7,42,now(),now())"#).await?;
    let before = snapshot(t).await?;
    call(
        t,
        Method::PUT,
        "/tasks/42",
        Some(&json!({"parentTaskId":8})),
        400,
    )
    .await?;
    assert_eq!(snapshot(t).await?, before);
});
reference_test!(cannot_attach_across_boards, SETUP, |t| {
    parents(t).await?;
    t.sql(r#"INSERT INTO boards(id,project_id,title,"createdAt","updatedAt") VALUES(21,30,'Other',now(),now());UPDATE board_columns SET board_id=21 WHERE id=11"#).await?;
    let before = snapshot(t).await?;
    call(
        t,
        Method::PUT,
        "/tasks/42",
        Some(&json!({"parentTaskId":8})),
        400,
    )
    .await?;
    assert_eq!(snapshot(t).await?, before);
});
reference_test!(field_diff_ignores_empty_editor, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,title,column_id,created_by_id,"order","createdAt","updatedAt") VALUES
      (40,8,'A',10,7,0,now(),now()),(41,9,'B',10,7,1,now(),now()),(8,4,'Parent',10,7,2,now(),now()),(43,13,'Trailing',10,7,3,now(),now());
      UPDATE tasks SET title='Старое название',description=NULL,priority='low',parent_task_id=8,"order"=0 WHERE id=42;
      INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(42,2,now(),now())"#).await?;
    let r=call(t,Method::PUT,"/tasks/42",Some(&json!({"title":"Новое название","description":"<p><br></p>","assigneeIds":[3],"parentTaskId":null})),200).await?;
    assert_eq!(r["parentTaskId"], Value::Null);
    assert_eq!(r["order"], 3);
    assert_eq!(
        sqlx::query_scalar::<_, i32>(r#"SELECT "order" FROM tasks WHERE id=43"#)
            .fetch_one(&t.db)
            .await?,
        4
    );
    let e: Value =
        sqlx::query_scalar("SELECT to_jsonb(e) FROM activity_events e WHERE entity_id='42'")
            .fetch_one(&t.db)
            .await?;
    assert_eq!(e["project_id"], 30);
    assert_eq!(e["actor_user_id"], 7);
    assert_eq!(e["action_type"], "updated");
    assert_eq!(
        e["changes"],
        json!([{"field":"title","before":"Старое название","after":"Новое название"},{"field":"parentTaskId","before":8,"after":null},{"field":"order","before":0,"after":3},{"field":"assigneeIds","before":[2],"after":[3]}])
    );
});
reference_test!(creating_subtask_records_both_histories, SETUP, |t| {
    t.sql(r#"UPDATE projects SET task_counter=4,task_attribute_definitions='[{"id":"approved","name":"Подтверждено","type":"boolean"},{"id":"reviewers","name":"Проверяющие","type":"participants"},{"id":"review-date","name":"Дата проверки","type":"date"},{"id":"note","name":"Примечание","type":"text"},{"id":"estimate","name":"Оценка","type":"number"}]' WHERE id=30;
        UPDATE tasks SET id=10,task_number=5 WHERE id=42; SELECT setval(pg_get_serial_sequence('tasks','id'),10)"#).await?;
    let mut attrs = json!({"approved":true,"reviewers":[7,8],"review-date":"2026-10-01","note":"Нужна повторная проверка","estimate":12});
    let r=call(t,Method::POST,"/tasks/10/subtasks",Some(&json!({"title":"Новая подзадача","startDate":"2026-09-29T00:00:00.000Z","customAttributeValues":attrs})),201).await?;
    attrs["review-date"] = json!("2026-10-01T00:00:00.000Z");
    assert_eq!(r["id"], 11);
    assert_eq!(r["taskNumber"], 6);
    assert_eq!(r["customAttributeValues"], attrs);
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT task_counter FROM projects WHERE id=30")
            .fetch_one(&t.db)
            .await?,
        6
    );
    let events: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(e) FROM activity_events e ORDER BY id")
            .fetch_all(&t.db)
            .await?;
    assert_eq!(events.len(), 2);
    for e in &events {
        assert_eq!(e["project_id"], 30);
        assert_eq!(e["actor_user_id"], 7);
    }
    assert_eq!(events[0]["entity_id"], "11");
    assert_eq!(events[0]["action_type"], "created");
    assert_eq!(events[1]["entity_id"], "10");
    assert_eq!(events[1]["action_type"], "updated");
    assert_eq!(events[1]["changes"], json!([]));
    let m = &events[1]["metadata"];
    assert_eq!(m["eventType"], "subtask_created");
    assert_eq!(m["subtaskId"], 11);
    assert_eq!(m["subtaskTitle"], "Новая подзадача");
    assert_eq!(m["taskNumber"], 6);
});
reference_test!(history_uses_project_and_task, SETUP, |t| {
    t.sql(r#"INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(31,'Other','OTR',7,now(),now());
        INSERT INTO activity_events(id,project_id,entity_type,entity_id,action_type) VALUES(1,30,'task','42','updated'),(2,31,'task','42','updated'),(3,30,'task','43','updated'),(4,30,'board','42','updated'),(100,30,'task','42','updated')"#).await?;
    let r = call(
        t,
        Method::GET,
        "/tasks/42/history?limit=25&beforeId=100",
        None,
        200,
    )
    .await?;
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    assert_eq!(r["items"][0]["id"], 1);
    assert!(r["nextCursor"].is_null());
    t.request(
        Some("qa.outsider.token"),
        Method::GET,
        "/tasks/42/history?limit=25&beforeId=100",
        None,
        404,
    )
    .await?;
});
reference_test!(time_entries_cursor, SETUP, |t| {
    t.sql(r#"INSERT INTO task_time_entries(id,task_id,user_id,created_by_id,duration_minutes,comment,"createdAt") SELECT n,42,7,7,CASE WHEN n=3 THEN 80 ELSE 20 END,CASE WHEN n=3 THEN 'Проверил результат' END,'2026-09-30T10:00Z' FROM generate_series(1,3)n"#).await?;
    let r = call(
        t,
        Method::GET,
        "/tasks/42/time-entries?beforeId=10&limit=2",
        None,
        200,
    )
    .await?;
    let a = r["items"].as_array().unwrap();
    assert_eq!(
        a.iter()
            .map(|v| v["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [3, 2]
    );
    assert_eq!(a[0]["durationMinutes"], 80);
    assert_eq!(a[0]["comment"], "Проверил результат");
    assert_eq!(a[0]["actor"]["login"], "Admin.A.A");
    assert_eq!(r["nextCursor"], 2);
});
reference_test!(time_insert_records_current_actor, SETUP, |t| {
    let r = call(
        t,
        Method::POST,
        "/tasks/42/time-entries",
        Some(&json!({"durationMinutes":80,"comment":"  Проверил результат  "})),
        201,
    )
    .await?;
    assert_eq!(r["durationMinutes"], 80);
    let stored: (i32, i32, i32, String) =
        sqlx::query_as("SELECT task_id,user_id,created_by_id,comment FROM task_time_entries")
            .fetch_one(&t.db)
            .await?;
    assert_eq!(stored, (42, 7, 7, "Проверил результат".into()));
});

mod movement;
