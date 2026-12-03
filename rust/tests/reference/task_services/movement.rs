use super::*;
const MOVE: &str = r#"
INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") VALUES(7,'Admin.A.A','Admin.A.A','service-7',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,task_counter,"createdAt","updatedAt") VALUES(1,'Source','SRC',7,6,now(),now()),(2,'Target','DST',7,100,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,7,now(),now()),(2,7,now(),now());
INSERT INTO boards(id,project_id,title,"createdAt","updatedAt") VALUES(20,1,'Source',now(),now()),(40,2,'Target',now(),now());
INSERT INTO board_columns(id,board_id,title,"createdAt","updatedAt") VALUES(10,20,'Source',now(),now()),(30,40,'Target',now(),now());
INSERT INTO tasks(id,task_number,controller_ids,title,column_id,created_by_id,parent_task_id,"order","createdAt","updatedAt") VALUES(1,5,ARRAY[7],'Root',10,7,NULL,3,now(),now()),(2,6,ARRAY[7],'Child',10,7,1,0,now(),now());
INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(1,7,now(),now()),(2,7,now(),now());
INSERT INTO project_tags(project_id,label,color,"createdAt","updatedAt") VALUES(1,'Source tag','blue',now(),now());
INSERT INTO task_tags(task_id,project_tag_id,"createdAt","updatedAt") VALUES(1,1,now(),now()),(2,1,now(),now());
"#;
async fn move_task(t: &Case, id: i32, status: u16) -> Result<Value> {
    call(
        t,
        Method::PATCH,
        &format!("/tasks/{id}/move"),
        Some(&json!({"columnId":30,"order":0})),
        status,
    )
    .await
}
fn events<'a>(rows: &'a [Value], kind: &str) -> Vec<&'a Value> {
    rows.iter()
        .filter(|e| e[0] == kind)
        .map(|e| &e[1])
        .collect()
}
async fn history(t: &Case) -> Result<Vec<Value>> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(e) FROM activity_events e ORDER BY id")
            .fetch_all(&t.db)
            .await?,
    )
}
reference_test!(cross_project_hierarchy, MOVE, |t| {
    let source = BoardEvents::listen(t, OWNER, 20).await?;
    let dest = BoardEvents::listen(t, OWNER, 40).await?;
    let res = move_task(t, 1, 200).await?;
    assert_eq!(res["id"], 1);
    assert_eq!(res["subtasks"][0]["id"], 2);
    let rows = snapshot(t).await?;
    assert_eq!(rows[0]["column_id"], 30);
    assert_eq!(rows[1]["column_id"], 30);
    assert_eq!(rows[0]["task_number"], 101);
    assert_eq!(rows[1]["task_number"], 102);
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT task_counter FROM projects WHERE id=2")
            .fetch_one(&t.db)
            .await?,
        102
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM task_tags WHERE task_id IN(1,2)")
            .fetch_one(&t.db)
            .await?,
        0
    );
    for packets in [source.events().await?, dest.events().await?] {
        let messages = events(&packets, "task:relocated");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["taskIds"], json!([1, 2]));
        assert_eq!(messages[0]["toProjectId"], 2);
    }
    let history = history(t).await?;
    assert_eq!(history.len(), 4);
    assert!(history.iter().any(|e| e["project_id"] == 2
        && e["entity_id"] == "1"
        && e["actor_user_id"] == 7
        && e["metadata"]["direction"] == "in"));
});
async fn same_board(t: &Case, id: i32) -> Result<()> {
    t.sql(
        r#"UPDATE board_columns SET board_id=20 WHERE id=30;UPDATE tasks SET "order"=0 WHERE id=1"#,
    )
    .await?;
    let old = snapshot(t).await?;
    let socket = BoardEvents::listen(t, OWNER, 20).await?;
    let r = move_task(t, id, 200).await?;
    assert_eq!(r["id"], id);
    assert_eq!(r["columnId"], 30);
    assert_eq!(r["order"], 0);
    let rows = snapshot(t).await?;
    let other = if id == 1 { 1 } else { 0 };
    assert_eq!(rows[other], old[other]);
    let packets = socket.events().await?;
    assert_eq!(
        events(&packets, "task:moved"),
        [&json!({"taskId":id,"taskIds":[id],"fromColumnId":10,"toColumnId":30,"order":0})]
    );
    assert!(events(&packets, "task:relocated").is_empty());
    let h = history(t).await?;
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["entity_id"], id.to_string());
    assert_eq!(h[0]["metadata"]["rootTaskId"], 1);
    assert_eq!(h[0]["metadata"]["hierarchySize"], 1);
    assert_eq!(h[0]["metadata"]["direction"], "within");
    Ok(())
}
reference_test!(root_move_preserves_child_status, MOVE, |t| {
    same_board(t, 1).await?;
});
reference_test!(child_move_preserves_parent, MOVE, |t| {
    same_board(t, 2).await?;
});
reference_test!(
    board_drop_clamps_the_requested_position_before_storing_it,
    SETUP,
    |t| {
        t.sql(r#"INSERT INTO tasks(id,task_number,title,column_id,created_by_id,"order","createdAt","updatedAt")
        VALUES(43,13,'Second root',10,7,3,now(),now())"#).await?;
        const APPEND: i64 = 9_007_199_254_740_991;
        for (task, requested, expected) in [
            (42, APPEND, vec![42]),
            (43, APPEND, vec![42, 43]),
            (42, APPEND - 1, vec![43, 42]),
            (42, 0, vec![42, 43]),
        ] {
            let moved = call(
                t,
                Method::PATCH,
                &format!("/tasks/{task}/move"),
                Some(&json!({"columnId":11,"order":requested})),
                200,
            )
            .await?;
            assert_eq!(moved["columnId"], 11);
            assert_eq!(
                moved["order"],
                expected.iter().position(|&id| id == task).unwrap()
            );
            let saved: Vec<(i32, i32)> = sqlx::query_as(
                r#"SELECT id,"order" FROM tasks WHERE column_id=11 ORDER BY "order",id"#,
            )
            .fetch_all(&t.db)
            .await?;
            assert_eq!(
                saved,
                expected
                    .into_iter()
                    .enumerate()
                    .map(|(order, id)| (id, order as i32))
                    .collect::<Vec<_>>()
            );
        }
    }
);
reference_test!(cross_board_child_is_rejected, MOVE, |t| {
    let before = snapshot(t).await?;
    let s = BoardEvents::listen(t, OWNER, 20).await?;
    let r = move_task(t, 2, 400).await?;
    assert_eq!(
        r["message"],
        "Подзадачу можно перемещать только между колонками текущей доски"
    );
    assert_eq!(snapshot(t).await?, before);
    assert!(history(t).await?.is_empty());
    assert!(events(&s.events().await?, "task:moved").is_empty());
});
