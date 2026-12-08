use super::*;

async fn board(t: &Case, title: &str) -> Result<i32> {
    Ok(sqlx::query_scalar(r#"INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES($1,1,now(),now()) RETURNING id"#).bind(title).fetch_one(&t.db).await?)
}
async fn column(t: &Case, board: i32, title: &str, status: Option<&str>) -> Result<i32> {
    Ok(sqlx::query_scalar(r#"INSERT INTO board_columns(title,board_id,status,"createdAt","updatedAt") VALUES($1,$2,$3,now(),now()) RETURNING id"#)
        .bind(title).bind(board).bind(status).fetch_one(&t.db).await?)
}
async fn movement(t: &Case, user: &str, to: i32, status: u16) -> Result<Value> {
    write(
        t,
        user,
        Method::PATCH,
        "/tasks/1/move",
        json!({"columnId":to,"order":0}),
        status,
    )
    .await
}
async fn create(t: &Case, user: &str, path: &str, title: &str, status: u16) -> Result<Value> {
    write(t, user, Method::POST, path, json!({"title":title}), status).await
}

reference_test!(restore_controllers_without_changing_author, SETUP, |t| {
    let id:i64=sqlx::query_scalar(r#"INSERT INTO tasks(title,task_number,column_id,created_by_id,controller_ids,"createdAt","updatedAt")
        VALUES('Recovered controllers',50,1,2,'{}',now(),now()) RETURNING id::bigint"#).fetch_one(&t.db).await?;
    let saved = task(t, id).await?;
    assert_eq!(saved["controller_ids"], json!([1]));
    assert_eq!(saved["created_by_id"], 2);
    sqlx::query("UPDATE tasks SET controller_ids='{}' WHERE id=$1")
        .bind(id)
        .execute(&t.db)
        .await?;
    assert_eq!(task(t, id).await?["controller_ids"], json!([1]));
});

reference_test!(executor_edits_standard_attributes, SETUP, |t| {
    executor(t, 2).await?;
    rules(
        t,
        json!({"assignee":{"canEditAttributes":true},"responsible":{"canEditAttributes":true}}),
    )
    .await?;
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    let v = json!({"linkedEntity":{"type":"detal","id":123,"name":"Member part","designation":""},"priority":"high","approvalStatus":"yes","startDate":"2026-10-11T00:00:00.000Z","dueDate":"2026-10-21T00:00:00.000Z","tagIds":[]});
    patch(t, MEMBER, v.clone(), 200).await?;
    let row = task(t, 1).await?;
    assert_eq!(row["priority"], "high");
    assert_eq!(row["approval_status"], "yes");
    assert_eq!(row["linked_entity"]["id"], 123);
    for (column, field) in [("start_date", "startDate"), ("due_date", "dueDate")] {
        assert_eq!(instant(&row[column]), instant(&v[field]));
    }
    let assignments: i64 =
        sqlx::query_scalar("SELECT count(*) FROM task_assignees WHERE task_id=1 AND user_id=2")
            .fetch_one(&t.db)
            .await?;
    assert_eq!(assignments, 1);
    assert_eq!(row["controller_ids"], json!([1]));
    assert!(event_count(&socket.events().await?, "task:updated") > 0);
    patch(t, MEMBER, json!({"dueDate":"2026-10-01T00:00:00Z"}), 400).await?;
    rules(t, json!({"assignee":{"canEditAttributes":false}})).await?;
    patch(t, MEMBER, json!({"assigneeIds":[3]}), 403).await?;
    patch(
        t,
        MEMBER,
        json!({"priority":"low","controllerIds":[2]}),
        403,
    )
    .await?;
    assert_eq!(task(t, 1).await?["priority"], "high");
    patch(t, MEMBER, json!({"priority":"low"}), 403).await?;
    patch(t, OWNER, json!({"priority":"low"}), 200).await?;
});
reference_test!(executor_reparents_with_hierarchy_checks, SETUP, |t| {
    executor(t, 2).await?;
    rules(t, json!({"assignee":{"canEditAttributes":false}})).await?;
    t.sql(r#"INSERT INTO tasks(title,task_number,column_id,created_by_id,"createdAt","updatedAt") VALUES('Parent',2,1,1,now(),now())"#).await?;
    patch(t, MEMBER, json!({"parentTaskId":2}), 403).await?;
    t.sql(r#"INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(2,2,now(),now())"#).await?;
    rules(
        t,
        json!({"assignee":{"canEditAttributes":true},"responsible":{"canEditAttributes":true}}),
    )
    .await?;
    patch(t, MEMBER, json!({"parentTaskId":1}), 400).await?;
    patch(t, MEMBER, json!({"parentTaskId":2}), 200).await?;
    assert_eq!(task(t, 1).await?["parent_task_id"], 2);
    write(
        t,
        MEMBER,
        Method::PUT,
        "/tasks/2",
        json!({"parentTaskId":1}),
        400,
    )
    .await?;
    patch(t, MEMBER, json!({"parentTaskId":null}), 200).await?;
    let row = task(t, 1).await?;
    assert!(row["parent_task_id"].is_null());
    assert_eq!(row["controller_ids"], json!([1]));
    rules(t, json!({"assignee":{"canEditAttributes":false}})).await?;
    patch(t, MEMBER, json!({"parentTaskId":2}), 403).await?;
});
reference_test!(transfer_management_preserving_authorship, SETUP, |t| {
    executor(t, 3).await?;
    member(t, 1).await?;
    patch(t, OWNER, json!({"controllerIds":[1,3]}), 200).await?;
    patch(t, SECOND, json!({"title":"Controller update"}), 200).await?;
    patch(t, SECOND, json!({"controllerIds":[3]}), 200).await?;
    patch(t, OWNER, json!({"title":"Revoked author update"}), 403).await?;
    rules(t, json!({"otherMember":{"canEditAttributes":false}})).await?;
    patch(t, OWNER, json!({"controllerIds":[1]}), 403).await?;
    patch(
        t,
        OWNER,
        json!({"description":"<p>Shared description</p>"}),
        200,
    )
    .await?;
    patch(t, SECOND, json!({"dueDate":"2026-10-25T00:00:00Z"}), 200).await?;
    let row = task(t, 1).await?;
    assert_eq!(row["created_by_id"], 1);
    assert_eq!(row["controller_ids"], json!([3]));
    rules(t, json!({"otherMember":{"moveFromColumnIds":[]}})).await?;
    t.sql("UPDATE board_columns SET move_permission='creators_only'")
        .await?;
    let target = column(t, 1, "Controller target", None).await?;
    movement(t, OWNER, target, 403).await?;
    movement(t, SECOND, target, 200).await?;
    let history: Vec<Value> =
        sqlx::query_scalar("SELECT changes FROM activity_events WHERE entity_id='1'")
            .fetch_all(&t.db)
            .await?;
    assert!(
        history
            .iter()
            .flat_map(|h| h.as_array().unwrap())
            .any(|c| c["field"] == "controllerIds" && c["after"] == json!([3]))
    );
});

reference_test!(
    responsible_assigns_without_granting_management,
    SETUP,
    |t| {
        executor(t, 2).await?;
        member(t, 3).await?;
        rules(t, json!({"assignee":{"canEditAttributes":false},"responsible":{"canEditAttributes":false}})).await?;
        patch(t, OWNER, json!({"responsibleIds":[2]}), 200).await?;
        patch(t, MEMBER, json!({"assigneeIds":[3]}), 200).await?;
        for body in [
            json!({"responsibleIds":[2,3]}),
            json!({"controllerIds":[2]}),
            json!({"assigneeIds":[],"responsibleIds":[]}),
        ] {
            patch(t, MEMBER, body, 403).await?;
        }
        assert_eq!(task(t, 1).await?["responsible_ids"], json!([2]));
        assert_eq!(
            sqlx::query_scalar::<_, i32>("SELECT user_id FROM task_assignees WHERE task_id=1")
                .fetch_all(&t.db)
                .await?,
            [3]
        );
        rules(
            t,
            json!({"assignee":{"canEditAttributes":false},"responsible":{"canEditAttributes":true},"otherMember":{"canEditAttributes":false}}),
        )
        .await?;
        patch(t, MEMBER, json!({"timeNormMinutes":45}), 200).await?;
        patch(t, SECOND, json!({"assigneeIds":[2]}), 403).await?;
        patch(t, OWNER, json!({"responsibleIds":[]}), 200).await?;
        patch(t, MEMBER, json!({"assigneeIds":[]}), 403).await?;
    }
);
reference_test!(
    project_attribute_rule_controls_task_assignments,
    SETUP,
    |t| {
        member(t, 2).await?;
        let assignments = json!({"controllerIds":[3],"responsibleIds":[3],"assigneeIds":[3]});
        patch(t, SECOND, assignments.clone(), 404).await?;
        patch(t, MEMBER, assignments.clone(), 400).await?;
        member(t, 3).await?;
        for ruleset in [
            Value::Null,
            json!({"otherMember":{"canEditAttributes":true}}),
        ] {
            rules(t, ruleset).await?;
            let saved = patch(t, MEMBER, assignments.clone(), 200).await?;
            assert_eq!(saved["controllerIds"], json!([3]));
            assert_eq!(saved["responsibleIds"], json!([3]));
            assert_eq!(saved["assignees"][0]["userId"], 3);
            assert_eq!(saved["createdById"], 1);
            patch(t, MEMBER, json!({"title":"Restricted"}), 403).await?;
            patch(t, MEMBER, json!({"controllerIds":[]}), 400).await?;
        }
        rules(t, json!({"otherMember":{"canEditAttributes":true},"boards":[{"boardId":1,"otherMember":{"canEditAttributes":false}}]})).await?;
        for (field, value) in [
            ("controllerIds", json!([2])),
            ("responsibleIds", json!([])),
            ("assigneeIds", json!([])),
        ] {
            patch(t, MEMBER, json!({field:value}), 403).await?;
        }
        let row = task(t, 1).await?;
        assert_eq!(row["controller_ids"], json!([3]));
        assert_eq!(row["responsible_ids"], json!([3]));
    }
);

reference_test!(combine_roles_for_archive_movement, SETUP, |t| {
    executor(t, 2).await?;
    member(t, 3).await?;
    let archive = column(t, 1, "Archive", Some("archived")).await?;
    rules(t,json!({"assignee":{"moveFromColumnIds":[1],"moveToColumnIds":[]},"responsible":{"moveFromColumnIds":[],"moveToColumnIds":[archive]},"otherMember":{"moveToColumnIds":[]}})).await?;
    movement(t, MEMBER, archive, 403).await?;
    movement(t, SECOND, archive, 403).await?;
    assert_eq!(task(t, 1).await?["column_id"], 1);
    patch(t, OWNER, json!({"responsibleIds":[2]}), 200).await?;
    t.sql("UPDATE board_columns SET move_permission='creators_only' WHERE id=1")
        .await?;
    movement(t, MEMBER, archive, 200).await?;
    assert_eq!(task(t, 1).await?["column_id"], archive);
});
reference_test!(archive_only_blocked_by_rule, SETUP, |t| {
    executor(t, 2).await?;
    let archive = column(t, 1, "Archive", Some("archived")).await?;
    rules(t, json!({"assignee":{"moveToColumnIds":[1]}})).await?;
    movement(t, MEMBER, archive, 403).await?;
    rules(t, Value::Null).await?;
    movement(t, MEMBER, archive, 200).await?;
    assert_eq!(task(t, 1).await?["column_id"], archive);
});
reference_test!(creation_group_matches_user_and_column, SETUP, |t| {
    executor(t, 2).await?;
    executor(t, 3).await?;
    let col = column(t, 1, "Other column", None).await?;
    let target = format!("/columns/{col}/tasks");
    rules(
        t,
        json!({"createRules":[{"userIds":[2],"columnIds":[col]},{"userIds":[3],"columnIds":[1]}]}),
    )
    .await?;
    create(t, MEMBER, ROOT, "Denied", 403).await?;
    create(t, MEMBER, &target, "Allowed", 201).await?;
    create(t, MEMBER, CHILD, "Denied", 403).await?;
    create(t, SECOND, CHILD, "Allowed", 201).await?;
    create(t, OWNER, &target, "Owner not listed", 403).await?;
    rules(t, json!({"createRules":null})).await?;
    create(t, MEMBER, ROOT, "Open to participants", 201).await?;
});
reference_test!(one_creator_list_per_scope, SETUP, |t| {
    executor(t, 2).await?;
    let other = column(t, 1, "Second column", None).await?;
    let b = board(t, "Restricted board").await?;
    let restricted = column(t, b, "Restricted column", None).await?;
    rules(
        t,
        json!({"createUserIds":[2],"boards":[{"boardId":b,"createUserIds":[]}]}),
    )
    .await?;
    create(t, MEMBER, ROOT, "Allowed", 201).await?;
    create(
        t,
        MEMBER,
        &format!("/columns/{other}/tasks"),
        "Allowed too",
        201,
    )
    .await?;
    create(t, MEMBER, CHILD, "Allowed child", 201).await?;
    create(t, OWNER, ROOT, "Owner not on list", 403).await?;
    create(
        t,
        MEMBER,
        &format!("/columns/{restricted}/tasks"),
        "Board denies creation",
        403,
    )
    .await?;
});
reference_test!(independent_source_and_target_board_rules, SETUP, |t| {
    executor(t, 2).await?;
    let b = board(t, "Second policy").await?;
    let target = column(t, b, "Target", None).await?;
    let mut source = json!({"boardId":1,"assignee":{"canEditAttributes":true,"moveFromColumnIds":[1]},"createRules":[]});
    let mut destination = json!({"boardId":b,"assignee":{"moveToColumnIds":[]}});
    rules(t, json!({"boards":[source,destination]})).await?;
    patch(t, MEMBER, json!({"priority":"high"}), 200).await?;
    create(t, MEMBER, ROOT, "Blocked", 403).await?;
    create(t, MEMBER, CHILD, "Blocked child", 403).await?;
    create(
        t,
        MEMBER,
        &format!("/columns/{target}/tasks"),
        "Allowed",
        201,
    )
    .await?;
    movement(t, MEMBER, target, 403).await?;
    source["assignee"] = json!({"moveFromColumnIds":[]});
    destination["assignee"] = json!({"moveToColumnIds":[target],"canEditAttributes":false});
    rules(t, json!({"boards":[source,destination]})).await?;
    movement(t, MEMBER, target, 403).await?;
    assert_eq!(task(t, 1).await?["column_id"], 1);
    rules(t, json!({"boards":[destination]})).await?;
    movement(t, MEMBER, target, 200).await?;
    assert_eq!(task(t, 1).await?["column_id"], target);
    patch(t, MEMBER, json!({"priority":"low"}), 403).await?;
});
reference_test!(unassigned_member_board_rules, SETUP, |t| {
    member(t, 2).await?;
    let b = board(t, "Board for other project members").await?;
    let target = column(t, b, "Allowed target", None).await?;
    let rule = json!({"moveFromColumnIds":[1],"moveToColumnIds":null,"canEditAttributes":true});
    rules(
        t,
        json!({"otherMember":rule,"boards":[{"boardId":b,"otherMember":{"moveToColumnIds":[]}}]}),
    )
    .await?;
    patch(t, MEMBER, json!({"priority":"high"}), 200).await?;
    patch(t, MEMBER, json!({"title":"Restricted"}), 403).await?;
    movement(t, MEMBER, target, 403).await?;
    rules(t,json!({"otherMember":rule,"boards":[{"boardId":b,"otherMember":{"moveToColumnIds":[target],"canEditAttributes":false}}]})).await?;
    movement(t, SECOND, target, 404).await?;
    movement(t, MEMBER, target, 200).await?;
    assert_eq!(task(t, 1).await?["column_id"], target);
    patch(t, MEMBER, json!({"priority":"low"}), 403).await?;
    rules(
        t,
        json!({"otherMember":rule,"assignee":{"canEditAttributes":false}}),
    )
    .await?;
    patch(t, MEMBER, json!({"priority":"low"}), 200).await?;
    t.sql(r#"INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(1,2,now(),now())"#).await?;
    patch(t, MEMBER, json!({"priority":"high"}), 403).await?;
});
reference_test!(controller_attribute_denial, SETUP, |t| {
    rules(
        t,
        json!({"controller":{"canEditAttributes":false},"responsible":{"canEditAttributes":true}}),
    )
    .await?;
    patch(t, OWNER, json!({"priority":"high"}), 403).await?;
    patch(t, OWNER, json!({"title":"Still editable"}), 200).await?;
    t.sql("UPDATE tasks SET responsible_ids=ARRAY[1]").await?;
    patch(t, OWNER, json!({"priority":"high"}), 200).await?;
});
reference_test!(cross_board_move_checks_child_roles, SETUP, |t| {
    executor(t, 2).await?;
    rules(t, json!({"otherMember":{"moveFromColumnIds":[]}})).await?;
    t.sql(r#"UPDATE tasks SET responsible_ids=ARRAY[2];
        INSERT INTO tasks(title,task_number,column_id,parent_task_id,created_by_id,"createdAt","updatedAt") VALUES('Independent child control',99,1,1,1,now(),now())"#).await?;
    let b = board(t, "Second board").await?;
    let target = column(t, b, "Archive", Some("archived")).await?;
    movement(t, MEMBER, target, 403).await?;
    assert_eq!(task(t, 1).await?["column_id"], 1);
    assert_eq!(task(t, 2).await?["column_id"], 1);
    t.sql("UPDATE tasks SET responsible_ids=ARRAY[2] WHERE id=2")
        .await?;
    movement(t, MEMBER, target, 200).await?;
    assert_eq!(task(t, 2).await?["column_id"], target);
});
