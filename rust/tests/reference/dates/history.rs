use super::*;

async fn child(t: &Case, title: &str, author: i32, dated: bool, description: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(r#"INSERT INTO tasks(title,task_number,column_id,parent_task_id,created_by_id,controller_ids,description,start_date,due_date,"createdAt","updatedAt")
        VALUES($1,2,1,1,$2,ARRAY[$2],$3,CASE WHEN $4 THEN '2026-10-10'::timestamptz ELSE now() END,CASE WHEN $4 THEN '2026-10-20'::timestamptz END,now(),now()) RETURNING id::bigint"#)
        .bind(title).bind(author).bind(description).bind(dated).fetch_one(&t.db).await?)
}
async fn assign(t: &Case, id: i64, user: i32) -> Result<()> {
    sqlx::query(r#"INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES($1,$2,now(),now())"#).bind(id).bind(user).execute(&t.db).await?;
    Ok(())
}
async fn last(t: &Case, id: i64) -> Result<(i32, Value)> {
    Ok(sqlx::query_as("SELECT actor_user_id,changes FROM activity_events WHERE entity_id=$1 ORDER BY id DESC LIMIT 1").bind(id.to_string()).fetch_one(&t.db).await?)
}
const REMOVE_MEMBER: &str = "DELETE FROM project_members WHERE project_id=1 AND user_id=2";
const REMOVE_ASSIGNEE: &str = "DELETE FROM task_assignees WHERE task_id=1 AND user_id=2";

reference_test!(concurrent_controller_transfers, SETUP, |t| {
    executor(t, 3).await?;
    member(t, 1).await?;
    rules(
        t,
        json!({"assignee":{"canEditAttributes":false},"otherMember":{"canEditAttributes":false}}),
    )
    .await?;
    patch(t, OWNER, json!({"controllerIds":[1,3]}), 200).await?;
    let a = json!({"controllerIds":[1]});
    let b = json!({"controllerIds":[3]});
    let (a, b) = tokio::try_join!(
        t.response(Some(OWNER), Method::PUT, TASK, Some(&a)),
        t.response(Some(SECOND), Method::PUT, TASK, Some(&b))
    )?;
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [200, 403]);
    assert_eq!(
        task(t, 1).await?["controller_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
});
reference_test!(executor_start_history, SETUP, |t| {
    executor(t, 2).await?;
    executor(t, 3).await?;
    for (token, actor, day) in [(MEMBER, 2, 12), (SECOND, 3, 13)] {
        patch(
            t,
            token,
            json!({"startDate":format!("2026-10-{day}T00:00:00Z")}),
            200,
        )
        .await?;
        let (actual, changes) = last(t, 1).await?;
        assert_eq!(actual, actor);
        assert_eq!(
            changes
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["field"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["startDate"]
        );
    }
    let row = task(t, 1).await?;
    assert_eq!(
        instant(&row["start_date"]),
        instant(&json!("2026-10-13T00:00:00.000Z"))
    );
    assert_eq!(
        instant(&row["due_date"]),
        instant(&json!("2026-10-20T00:00:00.000Z"))
    );
    assert_eq!(row["created_by_id"], 1);
});
macro_rules! deadline {
    ($name:ident,$child:expr)=>{reference_test!($name,SETUP,|t|{
        rules(t,json!({"assignee":{"canEditAttributes":false}})).await?;executor(t,2).await?;
        let id=if $child{let id=child(t,"Executor subtask",1,true,"").await?;assign(t,id,2).await?;id}else{1};
        let before=task(t,id).await?;let socket=BoardEvents::listen(t,OWNER,1).await?;
        for due in [json!("2026-10-23T00:00:00Z"),Value::Null]{write(t,MEMBER,Method::PUT,&format!("/tasks/{id}"),json!({"dueDate":due}),403).await?;}
        assert_eq!(task(t,id).await?,before);assert_eq!(count(t).await?,0);assert_eq!(event_count(&socket.events().await?,"task:updated"),0);
    });};
}
deadline!(executor_cannot_change_task_deadline, false);
deadline!(executor_cannot_change_child_deadline, true);
macro_rules! executor_description {
    ($name:ident,$child:expr)=>{reference_test!($name,SETUP,|t|{
        executor(t,2).await?;executor(t,3).await?;
        let id=if $child{let id=child(t,"Child task",1,true,"<p>Initial</p>").await?;assign(t,id,2).await?;assign(t,id,3).await?;id}else{1};
        let before=task(t,id).await?;let path=format!("/tasks/{id}");let socket=BoardEvents::listen(t,OWNER,1).await?;
        for (i,token,actor) in [(0,MEMBER,2),(1,SECOND,3)]{
            let description=format!(r#"<p>Executor {i}</p><img src="/test.png">"#);let mut body=json!({"description":description});
            if i==1 {body["startDate"]=json!("2026-10-13T00:00:00Z")}
            write(t,token,Method::PUT,&path,body,200).await?;
            let saved=task(t,id).await?;assert_eq!(saved["description"],description);assert_eq!(saved["title"],before["title"]);assert_eq!(saved["created_by_id"],1);
            let (recorder,changes)=last(t,id).await?;assert_eq!(recorder,actor);assert!(changes.as_array().unwrap().iter().any(|v|v["field"]=="description"));
        }
        write(t,MEMBER,Method::PUT,&path,json!({"description":""}),200).await?;
        assert_eq!(task(t,id).await?["description"],"");assert_eq!(event_count(&socket.events().await?,"task:updated"),3);
    });};
}
executor_description!(executor_edits_root_description, false);
executor_description!(executor_edits_child_description, true);
macro_rules! member_description {
    ($name:ident,$child:expr)=>{reference_test!($name,SETUP,|t|{
        member(t,2).await?;let id=if $child{child(t,"Unassigned child",1,false,"").await?}else{1};
        let before=task(t,id).await?;let path=format!("/tasks/{id}");let socket=BoardEvents::listen(t,OWNER,1).await?;
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM task_assignees WHERE task_id=$1").bind(id).fetch_one(&t.db).await?,0);
        for description in ["<p>Text from a project member</p>",""]{
            write(t,MEMBER,Method::PUT,&path,json!({"description":description}),200).await?;
            let response=t.request(Some(MEMBER),Method::GET,&path,None,200).await?;
            assert_eq!(response["description"],description);assert_eq!(response["title"],before["title"]);assert_eq!(response["createdById"],1);
            let saved=task(t,id).await?;for k in ["due_date","start_date"]{assert_eq!(saved[k],before[k]);}
            let (recorder,changes)=last(t,id).await?;assert_eq!(recorder,2);assert!(changes.as_array().unwrap().iter().any(|v|v["field"]=="description"));
        }
        assert_eq!(event_count(&socket.events().await?,"task:updated"),2);
    });};
}
member_description!(member_edits_root_description, false);
member_description!(member_edits_child_description, true);
reference_test!(private_or_archived_description, SETUP, |t| {
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    t.request(
        None,
        Method::PUT,
        TASK,
        Some(&json!({"description":"<p>No session</p>"})),
        401,
    )
    .await?;
    patch(t, MEMBER, json!({"description":"<p>No access</p>"}), 404).await?;
    executor(t, 2).await?;
    t.sql(r#"UPDATE tasks SET "deletedAt"=now() WHERE id=1"#)
        .await?;
    patch(t, MEMBER, json!({"description":"<p>Archived</p>"}), 404).await?;
    assert_eq!(count(t).await?, 0);
    assert_eq!(event_count(&socket.events().await?, "task:updated"), 0);
});
reference_test!(child_description_and_parent_assignment, SETUP, |t| {
    rules(t, json!({"otherMember":{"canEditAttributes":false}})).await?;
    executor(t, 2).await?;
    let id = child(t, "Child task", 1, false, "").await?;
    let path = format!("/tasks/{id}");
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    write(
        t,
        MEMBER,
        Method::PUT,
        &path,
        json!({"description":"<p>Child description</p>"}),
        200,
    )
    .await?;
    write(
        t,
        MEMBER,
        Method::PUT,
        &path,
        json!({"startDate":"2026-10-12T00:00:00Z"}),
        403,
    )
    .await?;
    assert_eq!(
        task(t, id).await?["description"],
        "<p>Child description</p>"
    );
    assert_eq!(event_count(&socket.events().await?, "task:updated"), 1);
});
reference_test!(
    description_after_removing_assignment_and_membership,
    SETUP,
    |t| {
        executor(t, 2).await?;
        t.sql(REMOVE_ASSIGNEE).await?;
        let socket = BoardEvents::listen(t, OWNER, 1).await?;
        patch(
            t,
            MEMBER,
            json!({"description":"<p>Still a project member</p>"}),
            200,
        )
        .await?;
        let before = task(t, 1).await?;
        t.sql(REMOVE_MEMBER).await?;
        patch(
            t,
            MEMBER,
            json!({"description":"<p>Removed access</p>"}),
            404,
        )
        .await?;
        assert_eq!(task(t, 1).await?, before);
        assert_eq!(count(t).await?, 1);
        assert_eq!(event_count(&socket.events().await?, "task:updated"), 1);
    }
);
reference_test!(delayed_executor_start_keeps_deadline, SETUP, |t| {
    executor(t, 2).await?;
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    patch(
        t,
        MEMBER,
        json!({"description":"<p>Delayed start</p>","startDate":"2026-10-21T00:00:00Z"}),
        200,
    )
    .await?;
    let row = task(t, 1).await?;
    assert_eq!(row["description"], "<p>Delayed start</p>");
    assert_eq!(
        instant(&row["start_date"]),
        instant(&json!("2026-10-21T00:00:00.000Z"))
    );
    assert_eq!(
        instant(&row["due_date"]),
        instant(&json!("2026-10-20T00:00:00.000Z"))
    );
    assert_eq!(count(t).await?, 1);
    assert_eq!(event_count(&socket.events().await?, "task:updated"), 1);
});
reference_test!(creator_is_not_project_owner, SETUP, |t| {
    member(t, 2).await?;
    t.sql("UPDATE tasks SET created_by_id=2,controller_ids=ARRAY[2] WHERE id=1")
        .await?;
    patch(t,MEMBER,json!({"title":"Creator edit","description":"<p>Creator description</p>","priority":"high","startDate":"2026-10-11T00:00:00Z","dueDate":"2026-10-23T00:00:00Z","approvalStatus":"yes","customAttributeValues":{},"assigneeIds":[],"tagIds":[]}),200).await?;
    let row = task(t, 1).await?;
    assert_eq!(row["title"], "Creator edit");
    assert_eq!(row["created_by_id"], 2);
    patch(t, OWNER, json!({"title":"Owner override"}), 403).await?;
    patch(t, OWNER, json!({"dueDate":"2026-10-24T00:00:00Z"}), 200).await?;
});
reference_test!(removed_executor_cannot_change_start, SETUP, |t| {
    rules(t, json!({"otherMember":{"canEditAttributes":false}})).await?;
    executor(t, 2).await?;
    t.sql(REMOVE_ASSIGNEE).await?;
    patch(t, MEMBER, json!({"startDate":"2026-10-12T00:00:00Z"}), 403).await?;
    assert_eq!(
        instant(&task(t, 1).await?["start_date"]),
        instant(&json!("2026-10-10T00:00:00.000Z"))
    );
    assert_eq!(count(t).await?, 0);
});
reference_test!(inline_child_creator_and_assignees, SETUP, |t| {
    executor(t, 2).await?;
    let id = child(t, "Executor subtask", 2, false, "").await?;
    assign(t, id, 1).await?;
    let r = t.request(Some(OWNER), Method::GET, TASK, None, 200).await?;
    let children = r["subtasks"].as_array().unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["id"], id);
    assert_eq!(children[0]["createdById"], 2);
    let people = children[0]["assignees"].as_array().unwrap();
    assert_eq!(people.len(), 1);
    assert_eq!(people[0]["taskId"], id);
    assert_eq!(people[0]["userId"], 1);
});
reference_test!(revoked_member_cannot_delay, SETUP, |t| {
    executor(t, 2).await?;
    let before = task(t, 1).await?;
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    t.sql(REMOVE_MEMBER).await?;
    patch(t, MEMBER, json!({"startDate":"2026-10-21T00:00:00Z"}), 404).await?;
    assert_eq!(task(t, 1).await?, before);
    assert_eq!(event_count(&socket.events().await?, "task:updated"), 0);
});
reference_test!(norms_responsibles_and_history, SETUP, |t| {
    executor(t, 2).await?;
    let r = write(
        t,
        OWNER,
        Method::POST,
        ROOT,
        json!({"title":"Planned task","responsibleIds":[2],"timeNormMinutes":90}),
        201,
    )
    .await?;
    assert_eq!(r["responsibleIds"], json!([2]));
    assert_eq!(r["timeNormMinutes"], 90);
    assert_eq!(r["controllerIds"], json!([1]));
    let id = r["id"].as_i64().unwrap();
    let child = write(
        t,
        OWNER,
        Method::POST,
        &format!("/tasks/{id}/subtasks"),
        json!({"title":"Planned subtask","responsibleIds":[2],"timeNormMinutes":15}),
        201,
    )
    .await?;
    assert_eq!(child["responsibleIds"], json!([2]));
    assert_eq!(child["timeNormMinutes"], 15);
    write(
        t,
        OWNER,
        Method::PUT,
        &format!("/tasks/{id}"),
        json!({"timeNormMinutes":null,"responsibleIds":[]}),
        200,
    )
    .await?;
    let saved = task(t, id).await?;
    assert_eq!(saved["responsible_ids"], json!([]));
    assert!(saved["time_norm_minutes"].is_null());
    assert!(task(t, 1).await?["time_norm_minutes"].is_null());
    let history = event_fields(t, id as i32).await?;
    for k in ["responsibleIds", "timeNormMinutes"] {
        assert!(history.iter().any(|v| v == k))
    }
});
reference_test!(concurrent_partial_date_edits, SETUP, |t| {
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    let start = json!({"startDate":"2026-10-18T00:00:00Z"});
    let due = json!({"dueDate":"2026-10-12T00:00:00Z"});
    let mut gate = t.db.begin().await?;
    sqlx::query("SELECT id FROM projects WHERE id=1 FOR UPDATE")
        .execute(&mut *gate)
        .await?;
    let release_when_both_wait = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE '%FOR NO KEY UPDATE OF p%'").fetch_one(&t.db).await?;
                if waiting >= 2 { break; }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            Ok::<_, anyhow::Error>(())
        }).await??;
        gate.commit().await?;
        Ok::<_, anyhow::Error>(())
    };
    let (a, b, ()) = tokio::try_join!(
        t.response(Some(OWNER), Method::PUT, TASK, Some(&start)),
        t.response(Some(OWNER), Method::PUT, TASK, Some(&due)),
        release_when_both_wait
    )?;
    let mut responses = [a, b];
    responses.sort_by_key(|r| r.0);
    assert_eq!([responses[0].0, responses[1].0], [200, 400]);
    assert_eq!(responses[1].1["message"], ORDER_ERROR);
    let saved = task(t, 1).await?;
    assert!(instant(&saved["due_date"]) >= instant(&saved["start_date"]));
    assert_eq!(count(t).await?, 1);
    assert_eq!(event_count(&socket.events().await?, "task:updated"), 1);
});
