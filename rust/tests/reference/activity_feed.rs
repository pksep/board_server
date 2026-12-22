use super::{events::BoardEvents, *};

const OWNER: &str = "qa.activity-owner.token";
const FIRST: &str = "qa.activity-first.token";
const SECOND: &str = "qa.activity-second.token";
const OUTSIDER: &str = "qa.activity-outsider.token";
const FEED: &str = "/activity/task-feed";
const SETUP: &str = include_str!("activity_feed.sql");
async fn seed(t: &Case) -> Result<Value> {
    t.request(Some(OWNER),Method::POST,"/columns/1/tasks",Some(&json!({"title":"Assigned task","assigneeIds":[2],"startDate":"2026-10-08","dueDate":"2026-10-12"})),201).await
}
async fn get(t: &Case, user: &str, path: &str) -> Result<Value> {
    t.request(Some(user), Method::GET, path, None, 200).await
}
async fn feed(t: &Case, user: &str, q: &str) -> Result<Value> {
    get(t, user, &format!("{FEED}{q}")).await
}
async fn counts(t: &Case, user: &str) -> Result<Value> {
    get(t, user, &format!("{FEED}/counts")).await
}
async fn mark(t: &Case, user: &str, body: Value, status: u16) -> Result<Value> {
    t.request(
        Some(user),
        Method::PATCH,
        &format!("{FEED}/read"),
        Some(&body),
        status,
    )
    .await
}
async fn edit(t: &Case, user: &str, body: Value) -> Result<Value> {
    t.request(Some(user), Method::PUT, "/tasks/1", Some(&body), 200)
        .await
}
async fn move_to(t: &Case, col: i32) -> Result<Value> {
    t.request(
        Some(OWNER),
        Method::PATCH,
        "/tasks/1/move",
        Some(&json!({"columnId":col,"order":0})),
        200,
    )
    .await
}
fn items(v: &Value) -> &[Value] {
    v["items"].as_array().unwrap()
}
fn ids(v: &Value) -> Vec<i64> {
    items(v).iter().map(|r| r["id"].as_i64().unwrap()).collect()
}
async fn lengths(t: &Case, first: usize, second: usize) -> Result<()> {
    assert_eq!(items(&feed(t, FIRST, "").await?).len(), first);
    assert_eq!(items(&feed(t, SECOND, "").await?).len(), second);
    Ok(())
}

reference_test!(canonical_history_actor_and_snapshot, SETUP, |t| {
    let task = seed(t).await?;
    let page = feed(t, FIRST, "").await?;
    let history = get(t, OWNER, "/tasks/1/history").await?;
    assert_eq!(items(&page).len(), 1);
    let r = &page["items"][0];
    let h = &history["items"][0];
    assert_eq!(r["id"], h["id"]);
    assert_eq!(r["changes"], h["changes"]);
    assert_eq!(r["actor"]["id"], 1);
    assert_eq!(r["taskId"], task["id"]);
    assert_eq!(r["taskTitle"], task["title"]);
    assert_eq!(r["taskNumber"], task["taskNumber"]);
    assert_eq!(r["projectPrefix"], "ACTA");
    assert_eq!(
        counts(t, FIRST).await?,
        json!({"total":1,"projects":{"1":1}})
    );
    for user in [OWNER, OUTSIDER] {
        assert!(items(&feed(t, user, "").await?).is_empty());
    }
    assert_eq!(counts(t, OUTSIDER).await?, json!({"total":0,"projects":{}}));
});

reference_test!(action_history_filters_before_pagination, SETUP, |t| {
    seed(t).await?;
    edit(t, OWNER, json!({"title":"Renamed task"})).await?;
    let query = "?scope=all&history=true&limit=1&search=acta-1&erpActorIds=98300";
    let first = feed(t, FIRST, query).await?;
    assert_eq!(first["history"], true);
    assert_eq!(items(&first).len(), 1);
    assert_eq!(first["items"][0]["erpActorId"], "98300");
    let cursor = first["nextCursor"].as_i64().unwrap();
    let second = feed(t, FIRST, &format!("{query}&beforeId={cursor}")).await?;
    assert_eq!(items(&second).len(), 1);
    assert!(ids(&second)[0] < ids(&first)[0]);
    assert_eq!(second["nextCursor"], Value::Null);

    let title = feed(t, FIRST, "?scope=all&history=true&search=assigned").await?;
    assert_eq!(items(&title).len(), 1);
    assert!(items(&feed(t, OUTSIDER, query).await?).is_empty());
    let wrong_actor = feed(t, FIRST, "?scope=all&history=true&erpActorIds=98302").await?;
    assert!(items(&wrong_actor).is_empty());
    let wrong_date = feed(
        t,
        FIRST,
        "?scope=all&history=true&through=2000-01-01T00:00:00Z",
    )
    .await?;
    assert!(items(&wrong_date).is_empty());
});

reference_test!(outgoing_and_incoming_assignees, SETUP, |t| {
    seed(t).await?;
    edit(t, OWNER, json!({"assigneeIds":[3]})).await?;
    lengths(t, 2, 1).await?;
    edit(t, OWNER, json!({"priority":"urgent"})).await?;
    lengths(t, 2, 2).await?;
    edit(t, OWNER, json!({"assigneeIds":[]})).await?;
    assert_eq!(items(&feed(t, SECOND, "").await?).len(), 3);
    edit(t, OWNER, json!({"title":"No assignees"})).await?;
    lengths(t, 2, 3).await?;
});
reference_test!(retained_assignee_once, SETUP, |t| {
    seed(t).await?;
    edit(t, OWNER, json!({"assigneeIds":[2,3]})).await?;
    lengths(t, 2, 1).await?;
    edit(t, OWNER, json!({"assigneeIds":[2]})).await?;
    lengths(t, 3, 2).await?;
    edit(t, OWNER, json!({"priority":"high"})).await?;
    lengths(t, 4, 2).await?;
});
reference_test!(relocation_protects_both_histories, SETUP, |t| {
    seed(t).await?;
    t.sql(r#"INSERT INTO projects(title,prefix,created_by_id,task_counter,"createdAt","updatedAt") VALUES('Destination QA','DESTA',1,20,now(),now());
 INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(2,1,now(),now()),(2,2,now(),now());
 INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES('Destination board',2,now(),now());
 INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Destination column',2,now(),now());"#).await?;
    move_to(t, 3).await?;
    let page = feed(t, FIRST, "").await?;
    assert_eq!(items(&page).len(), 3);
    for (r, p, n, prefix) in [
        (&page["items"][0], 2, 21, "DESTA"),
        (&page["items"][1], 1, 1, "ACTA"),
    ] {
        assert_eq!(r["projectId"], p);
        assert_eq!(r["taskProjectId"], 2);
        assert_eq!(r["taskNumber"], n);
        assert_eq!(r["projectPrefix"], prefix);
    }
    let opened = get(t, FIRST, "/tasks/1").await?;
    assert_eq!(opened["columnId"], 3);
    assert_eq!(opened["column"]["boardId"], 2);
    t.sql("DELETE FROM project_members WHERE project_id=2 AND user_id=2")
        .await?;
    assert!(items(&feed(t, FIRST, "").await?).is_empty());
    assert_eq!(counts(t, FIRST).await?["total"], 0);
});
reference_test!(one_event_per_operation, SETUP, |t| {
    seed(t).await?;
    edit(t, FIRST, json!({"startDate":"2026-10-09"})).await?;
    edit(t, OWNER, json!({"dueDate":"2026-10-15","priority":"high"})).await?;
    move_to(t, 2).await?;
    let page = feed(t, FIRST, "").await?;
    let rows = items(&page);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["actionType"], "moved");
    assert_eq!(rows[1]["actorUserId"], 1);
    let fields = |r: &Value| {
        r["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["field"].clone())
            .collect::<Vec<_>>()
    };
    for k in ["dueDate", "priority"] {
        assert!(fields(&rows[1]).contains(&json!(k)));
    }
    assert_eq!(rows[2]["actorUserId"], 2);
    assert_eq!(fields(&rows[2]), [json!("startDate")]);
    edit(t, OWNER, json!({"priority":"high"})).await?;
    assert_eq!(items(&feed(t, FIRST, "").await?).len(), 4);
});
reference_test!(historical_title_and_number, SETUP, |t| {
    seed(t).await?;
    edit(t, OWNER, json!({"title":"Renamed task"})).await?;
    let p = feed(t, FIRST, "").await?;
    assert_eq!(p["items"][0]["taskTitle"], "Renamed task");
    assert_eq!(p["items"][1]["taskTitle"], "Assigned task");
});
reference_test!(mark_opened_snapshot_only, SETUP, |t| {
    seed(t).await?;
    let socket = BoardEvents::listen(t, FIRST, 1).await?;
    let snapshot = ids(&feed(t, FIRST, "").await?)[0];
    edit(t, OWNER, json!({"priority":"urgent"})).await?;
    mark(
        t,
        FIRST,
        json!({"taskId":1,"throughEventId":snapshot,"userId":3}),
        200,
    )
    .await?;
    assert_eq!(
        counts(t, FIRST).await?,
        json!({"total":1,"projects":{"1":1}})
    );
    let p = feed(t, FIRST, "").await?;
    assert_eq!(items(&p).len(), 2);
    assert!(p["items"][0]["readAt"].is_null());
    assert!(!p["items"][1]["readAt"].is_null());
    let body = json!({"taskId":1,"throughEventId":p["items"][0]["id"]});
    mark(t, OUTSIDER, body.clone(), 200).await?;
    assert_eq!(counts(t, FIRST).await?["total"], 1);
    socket.events().await?;
    mark(t, FIRST, body, 200).await?;
    assert_eq!(counts(t, FIRST).await?["total"], 0);
    assert_eq!(items(&feed(t, FIRST, "").await?).len(), 2);
    assert!(
        socket
            .events()
            .await?
            .contains(&json!(["activity:changed",{"readOnly":true}]))
    );
});
reference_test!(membership_rechecked_for_read, SETUP, |t| {
    seed(t).await?;
    t.sql("DELETE FROM project_members WHERE project_id=1 AND user_id=2")
        .await?;
    assert!(items(&feed(t, FIRST, "").await?).is_empty());
    assert_eq!(counts(t, FIRST).await?["total"], 0);
    mark(
        t,
        FIRST,
        json!({"taskId":1,"throughEventId":2147483647}),
        200,
    )
    .await?;
    t.sql(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,2,now(),now())"#).await?;
    assert_eq!(counts(t, FIRST).await?["total"], 1);
});
reference_test!(chronological_pages_validate_boundaries, SETUP, |t| {
    seed(t).await?;
    for v in ["low", "high", "urgent"] {
        edit(t, OWNER, json!({"priority":v})).await?;
    }
    let p = feed(t, FIRST, "?limit=2").await?;
    let next = feed(t, FIRST, &format!("?limit=2&beforeId={}", p["nextCursor"])).await?;
    assert_eq!(items(&p).len(), 2);
    assert_eq!(items(&next).len(), 2);
    assert!(next["nextCursor"].is_null());
    let a = ids(&p);
    assert!(a[0] > a[1]);
    assert_eq!(
        a.into_iter()
            .chain(ids(&next))
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4
    );
    for q in ["?limit=101", "?beforeId=-1"] {
        t.request(Some(FIRST), Method::GET, &format!("{FEED}{q}"), None, 400)
            .await?;
    }
    mark(t, FIRST, json!({"taskId":1,"throughEventId":-1}), 400).await?;
    t.request(None, Method::GET, FEED, None, 401).await?;
});
reference_test!(rejected_date_has_no_unread_event, SETUP, |t| {
    seed(t).await?;
    let socket = BoardEvents::listen(t, FIRST, 1).await?;
    let n = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_events")
        .fetch_one(&t.db)
        .await?;
    t.request(
        Some(OWNER),
        Method::PUT,
        "/tasks/1",
        Some(&json!({"dueDate":"2026-10-01"})),
        400,
    )
    .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_events")
            .fetch_one(&t.db)
            .await?,
        n
    );
    assert_eq!(counts(t, FIRST).await?["total"], 1);
    assert!(
        !socket
            .events()
            .await?
            .iter()
            .any(|e| e[0] == "activity:changed" || e[0] == "activity:general-changed")
    );
});
reference_test!(archived_event_opens_task, SETUP, |t| {
    seed(t).await?;
    t.request(Some(OWNER), Method::DELETE, "/tasks/1", None, 200)
        .await?;
    let p = feed(t, FIRST, "").await?;
    assert_eq!(p["items"][0]["actionType"], "deleted");
    get(t, FIRST, &format!("/tasks/{}", p["items"][0]["taskId"])).await?;
});
reference_test!(general_scope_and_personal_counters, SETUP, |t| {
    seed(t).await?;
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    assert!(items(&feed(t, OWNER, "").await?).is_empty());
    let p = feed(t, OWNER, "?scope=all&limit=20").await?;
    assert_eq!(items(&p).iter().filter(|r| r["taskId"] == 1).count(), 1);
    assert_eq!(p["items"][0]["isRecipient"], false);
    assert!(items(&feed(t, OUTSIDER, "?scope=all").await?).is_empty());
    assert_eq!(
        feed(t, FIRST, "?scope=all").await?["items"][0]["isRecipient"],
        true
    );
    assert_eq!(counts(t, OWNER).await?["total"], 0);
    edit(t, OWNER, json!({"assigneeIds":[]})).await?;
    socket.events().await?;
    edit(t, OWNER, json!({"title":"Unassigned general action"})).await?;
    let p = feed(t, OWNER, "?scope=all").await?;
    assert_eq!(items(&p).iter().filter(|r| r["taskId"] == 1).count(), 3);
    assert_eq!(p["items"][0]["taskTitle"], "Unassigned general action");
    let events = socket.events().await?;
    assert!(events.contains(&json!(["activity:general-changed",{"eventId":p["items"][0]["id"]}])));
    assert!(!events.iter().any(|e| e[0] == "activity:changed"));
});
reference_test!(burst_pagination_both_directions, SETUP, |t| {
    seed(t).await?;
    let snapshot = ids(&feed(t, FIRST, "").await?)[0];
    for n in 0..7 {
        edit(t, OWNER, json!({"title":format!("Delta {n}")})).await?;
    }
    let all = ids(&feed(t, FIRST, "").await?);
    let mut incoming = vec![];
    let mut cursor = Some(snapshot);
    while let Some(c) = cursor {
        let p = feed(t, FIRST, &format!("?afterId={c}&limit=3")).await?;
        assert!(items(&p).len() <= 3);
        incoming.extend(ids(&p));
        cursor = p["nextCursor"].as_i64();
        if let Some(next) = cursor {
            assert!(next > c);
        }
    }
    assert_eq!(
        incoming,
        all.iter()
            .copied()
            .rev()
            .filter(|i| *i > snapshot)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        ids(&feed(t, FIRST, &format!("?beforeId={}&limit=2", all[2])).await?),
        all[3..5]
    );
    for q in [
        format!("?beforeId={snapshot}&afterId={snapshot}"),
        "?scope=invalid".into(),
        "?afterId=-1".into(),
        "?limit=101".into(),
    ] {
        t.request(Some(FIRST), Method::GET, &format!("{FEED}{q}"), None, 400)
            .await?;
    }
});
reference_test!(task_and_project_read_boundaries, SETUP, |t| {
    seed(t).await?;
    let initial = ids(&feed(t, FIRST, "").await?)[0];
    feed(t, FIRST, "?scope=all").await?;
    feed(t, FIRST, "?limit=1").await?;
    assert_eq!(counts(t, FIRST).await?["total"], 1);
    assert_eq!(
        mark(t, FIRST, json!({"taskId":1}), 200).await?["throughEventId"],
        initial
    );
    assert_eq!(counts(t, FIRST).await?["total"], 0);
    edit(t, OWNER, json!({"priority":"high"})).await?;
    let snapshot = ids(&feed(t, FIRST, "").await?)[0];
    edit(t, OWNER, json!({"priority":"urgent"})).await?;
    mark(
        t,
        FIRST,
        json!({"projectId":1,"throughEventId":snapshot}),
        200,
    )
    .await?;
    assert_eq!(counts(t, FIRST).await?["total"], 1);
    assert_eq!(items(&feed(t, FIRST, "").await?).len(), 3);
    mark(t, OUTSIDER, json!({"projectId":1}), 200).await?;
    assert_eq!(counts(t, FIRST).await?["total"], 1);
    mark(t, FIRST, json!({"projectId":1}), 200).await?;
    assert_eq!(counts(t, FIRST).await?["total"], 0);
    for body in [json!({}), json!({"projectId":1,"taskId":1})] {
        mark(t, FIRST, body, 400).await?;
    }
});
reference_test!(revoked_project_removed_from_delta, SETUP, |t| {
    seed(t).await?;
    let snapshot = ids(&feed(t, FIRST, "?scope=all").await?)[0];
    t.sql("DELETE FROM project_members WHERE project_id=1 AND user_id=2")
        .await?;
    let p = feed(t, FIRST, &format!("?scope=all&afterId={snapshot}")).await?;
    assert!(items(&p).is_empty());
    assert!(
        !p["accessibleProjectIds"]
            .as_array()
            .unwrap()
            .contains(&json!(1))
    );
});
reference_test!(recipient_migration_is_idempotent, SETUP, |t| {
    seed(t).await?;
    let rows = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_event_recipients")
            .fetch_one(&t.db)
    };
    let before = rows().await?;
    for _ in 0..2 {
        t.sql(include_str!(
            "../../migrations/20261008120000-create-activity-event-recipients.up.sql"
        ))
        .await?;
    }
    assert_eq!(rows().await?, before);
});

mod notifications;
