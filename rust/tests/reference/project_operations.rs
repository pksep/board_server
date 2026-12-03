use super::*;
const OWNER: &str = "qa.project.token";
const MEMBER: &str = "qa.member.token";
const OUTSIDE: &str = "qa.nonmember.token";
const SETUP: &str = r#"
INSERT INTO users(id,initial,login,service_number,"createdAt","updatedAt")
SELECT id,'User '||id,'User '||id,'prj-'||id,now(),now() FROM unnest(ARRAY[10,20,30,42,43]) id;
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(1,'Read rules','READ',10,now(),now()),(7,'Project','PRJ',42,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,20,now(),now()),(7,42,now(),now()),(7,43,now(),now());
"#;
async fn request(
    t: &Case,
    token: &str,
    method: Method,
    path: &str,
    data: Option<&Value>,
    status: u16,
) -> Result<Value> {
    t.request(Some(token), method, path, data, status).await
}
async fn board_list(t: &Case, q: &str) -> Result<Value> {
    request(
        t,
        OWNER,
        Method::GET,
        &format!("/projects/7/boards?{q}"),
        None,
        200,
    )
    .await
}
async fn create_board(t: &Case, id: i32, title: &str, archived: bool) -> Result<()> {
    sqlx::query(r#"INSERT INTO boards(id,project_id,title,"order","createdAt","updatedAt","deletedAt") VALUES($1,7,$2,$1,now(),now(),CASE WHEN $3 THEN now() END)"#)
        .bind(id).bind(title).bind(archived).execute(&t.db).await?;
    Ok(())
}
async fn empty(t: &Case, archive: bool) -> Result<()> {
    create_board(t, 1, "Пустая доска", archive).await?;
    let p = board_list(
        t,
        if archive {
            "limit=20&archive=archived"
        } else {
            "limit=20"
        },
    )
    .await?;
    assert_eq!(p["total"], 1);
    assert_eq!(p["limit"], 20);
    assert_eq!(p["offset"], 0);
    assert_eq!(p["hasMore"], false);
    assert_eq!(p["items"].as_array().unwrap().len(), 1);
    let b = &p["items"][0];
    assert_eq!(b["id"], 1);
    assert_eq!(b["title"], "Пустая доска");
    assert_eq!(b["columns"], json!([]));
    assert_eq!(b["tasksCount"], 0);
    Ok(())
}
reference_test!(empty_active_board, SETUP, |t| {
    empty(t, false).await?;
});
reference_test!(empty_archived_board, SETUP, |t| {
    empty(t, true).await?;
});
reference_test!(project_counts_only_roots, SETUP, |t| {
    create_board(t, 1, "Первая доска", false).await?;
    create_board(t, 2, "Вторая доска", false).await?;
    t.sql(r#"INSERT INTO board_columns(id,board_id,title,"createdAt","updatedAt") VALUES(10,1,'A',now(),now()),(11,1,'B',now(),now()),(20,2,'C',now(),now());
        INSERT INTO tasks(id,task_number,created_by_id,column_id,title,parent_task_id,"createdAt","updatedAt")
        SELECT n,n,42,CASE WHEN n<3 THEN 10 ELSE 20 END,'Task '||n,CASE WHEN n=6 THEN 3 END,now(),now() FROM generate_series(1,6)n"#).await?;
    let p = board_list(t, "").await?;
    let b = p.as_array().unwrap();
    assert_eq!(b.len(), 2);
    assert_eq!(b[0]["id"], 1);
    assert_eq!(b[0]["title"], "Первая доска");
    assert_eq!(b[0]["tasksCount"], 2);
    assert_eq!(b[1]["id"], 2);
    assert_eq!(b[1]["title"], "Вторая доска");
    assert_eq!(b[1]["tasksCount"], 3);
    request(t, OUTSIDE, Method::GET, "/projects/7/boards", None, 404).await?;
});
reference_test!(board_page, SETUP, |t| {
    for (id, title) in [
        (1, "Первая доска"),
        (2, "Вторая доска"),
        (3, "Третья доска"),
    ] {
        create_board(t, id, title, false).await?;
    }
    t.sql(r#"INSERT INTO board_columns(id,board_id,title,"createdAt","updatedAt") VALUES(20,2,'Column',now(),now());
        INSERT INTO tasks(task_number,column_id,title,created_by_id,"createdAt","updatedAt") SELECT n,20,'Task '||n,42,now(),now() FROM generate_series(1,4)n"#).await?;
    let r = board_list(t, "limit=1&offset=1").await?;
    assert_eq!(r["total"], 3);
    assert_eq!(r["offset"], 1);
    assert_eq!(r["limit"], 1);
    assert_eq!(r["hasMore"], true);
    let b = &r["items"][0];
    assert_eq!(b["id"], 2);
    assert_eq!(b["title"], "Вторая доска");
    assert_eq!(b["tasksCount"], 4);
});
reference_test!(board_copies_columns_and_members, SETUP, |t| {
    create_board(t, 10, "Текущая доска", false).await?;
    t.sql(r#"SELECT setval(pg_get_serial_sequence('boards','id'),19);
    INSERT INTO board_columns(id,board_id,title,color,status,move_permission,"order","createdAt","updatedAt") VALUES
    (1,10,'Очередь','#111111','queued','creators_only',0,now(),now()),(2,10,'Готово','#22aa22',NULL,'any_actions',1,now(),now());
    SELECT setval(pg_get_serial_sequence('board_columns','id'),2)"#).await?;
    let b = request(
        t,
        OWNER,
        Method::POST,
        "/projects/7/boards",
        Some(&json!({"title":"Новая доска","sourceBoardId":10})),
        201,
    )
    .await?;
    assert_eq!(b["id"], 20);
    assert_eq!(b["membersIds"], json!([42, 43]));
    let cols:Vec<Value>=sqlx::query_scalar(r#"SELECT jsonb_build_array(board_id,title,color,status,move_permission,"order") FROM board_columns WHERE board_id=20 ORDER BY "order""#).fetch_all(&t.db).await?;
    assert_eq!(
        cols,
        vec![
            json!([20, "Очередь", "#111111", "queued", "creators_only", 0]),
            json!([20, "Готово", "#22aa22", null, "any_actions", 1])
        ]
    );
});
async fn project_fixture(t: &Case) -> Result<()> {
    t.sql(r#"UPDATE projects SET created_by_id=42,"createdAt"='2026-08-19T10:00Z' WHERE id=1; DELETE FROM project_members WHERE project_id=7; UPDATE projects SET created_by_id=10 WHERE id=7;
        INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(2,'Second','SEC',10,'2026-08-18T10:00Z',now());
        INSERT INTO project_members(project_id,user_id,"order","createdAt","updatedAt") VALUES(1,42,1,now(),now()),(2,42,0,now(),now()),(2,20,5,now(),now());"#).await
}
async fn order(t: &Case, u: i32) -> Result<Vec<(i32, i32)>> {
    Ok(sqlx::query_as(
        r#"SELECT project_id,"order" FROM project_members WHERE user_id=$1 ORDER BY project_id"#,
    )
    .bind(u)
    .fetch_all(&t.db)
    .await?)
}
reference_test!(personal_project_order, SETUP, |t| {
    project_fixture(t).await?;
    let r = request(t, OWNER, Method::GET, "/projects", None, 200).await?;
    assert_eq!(
        r.as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [2, 1]
    );
});
reference_test!(reorder_only_current_memberships, SETUP, |t| {
    project_fixture(t).await?;
    t.sql(r#"UPDATE project_members SET "order"=project_id WHERE user_id=42;
    CREATE TABLE order_updates(id serial);CREATE FUNCTION log_project_order() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO order_updates DEFAULT VALUES;RETURN NULL; END $$;
    CREATE TRIGGER log_project_order AFTER UPDATE ON project_members FOR EACH STATEMENT EXECUTE FUNCTION log_project_order();"#).await?;
    let other = order(t, 20).await?;
    request(
        t,
        OWNER,
        Method::PATCH,
        "/projects/reorder",
        Some(&json!({"ids":[2,1]})),
        200,
    )
    .await?;
    assert_eq!(order(t, 42).await?, [(1, 1), (2, 0)]);
    assert_eq!(order(t, 20).await?, other);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM order_updates")
            .fetch_one(&t.db)
            .await?,
        1
    );
});
reference_test!(incomplete_project_order_keeps_data, SETUP, |t| {
    project_fixture(t).await?;
    let before = order(t, 42).await?;
    request(
        t,
        OWNER,
        Method::PATCH,
        "/projects/reorder",
        Some(&json!({"ids":[1]})),
        400,
    )
    .await?;
    assert_eq!(order(t, 42).await?, before);
});
reference_test!(production_create, SETUP, |t| {
    t.sql(
        "DELETE FROM projects WHERE id=7; SELECT setval(pg_get_serial_sequence('projects','id'),6)",
    )
    .await?;
    let p = request(
        t,
        OWNER,
        Method::POST,
        "/projects",
        Some(&json!({"title":"Производственный проект","prefix":"PRD","showInProduction":true})),
        201,
    )
    .await?;
    assert_eq!(p["id"], 7);
    assert_eq!(p["showInProduction"], true);
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT show_in_production FROM projects WHERE id=7")
            .fetch_one(&t.db)
            .await?
    );
});
reference_test!(production_update, SETUP, |t| {
    t.sql("UPDATE projects SET show_in_production=true WHERE id=7")
        .await?;
    let p = request(
        t,
        OWNER,
        Method::PUT,
        "/projects/7",
        Some(&json!({"id":7,"showInProduction":false})),
        200,
    )
    .await?;
    assert_eq!(p["id"], 7);
    assert_eq!(p["showInProduction"], false);
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT show_in_production FROM projects WHERE id=7")
            .fetch_one(&t.db)
            .await?
    );
});
const READ_OWNER: &str = "qa.read-owner.token";
reference_test!(read_owner_without_membership, SETUP, |t| {
    let p = request(t, READ_OWNER, Method::GET, "/projects/1", None, 200).await?;
    assert_eq!(p["id"], 1);
    assert_eq!(p["createdById"], 10);
});
reference_test!(read_member, SETUP, |t| {
    let p = request(t, MEMBER, Method::GET, "/projects/1", None, 200).await?;
    assert_eq!(p["id"], 1);
    assert_eq!(p["createdById"], 10);
});
reference_test!(read_hidden_from_outsider, SETUP, |t| {
    request(t, OUTSIDE, Method::GET, "/projects/1", None, 404).await?;
});
reference_test!(only_owner_manages, SETUP, |t| {
    let data = json!({"id":1,"title":"Updated"});
    let p = request(t, READ_OWNER, Method::PUT, "/projects/1", Some(&data), 200).await?;
    assert_eq!(p["id"], 1);
    assert_eq!(p["createdById"], 10);
    request(t, MEMBER, Method::PUT, "/projects/1", Some(&data), 403).await?;
});
reference_test!(update_hidden_from_outsider, SETUP, |t| {
    request(
        t,
        OUTSIDE,
        Method::PUT,
        "/projects/1",
        Some(&json!({"id":1,"title":"Updated"})),
        404,
    )
    .await?;
});
