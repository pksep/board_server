//! tasks/tests/task-time-report.integration.spec.ts.
use super::*;
const SETUP: &str = include_str!("time.sql");
const OWNER: &str = "qa.time-owner.token";
const MEMBER: &str = "qa.time-member.token";
const OUTSIDER: &str = "qa.time-outsider.token";
const REPORT: &str = "/tasks/time-report";
const HISTORY: &str = "/tasks/1/time-entries";
const STANDALONE: &str = "/time-entries";
const PERIOD: &str = "start=2026-10-18T21:00:00Z&end=2026-10-25T21:00:00Z";
const UP: &str = include_str!("../../migrations/20261113120000-standalone-time-entries.up.sql");
const DOWN: &str = include_str!("../../migrations/20261113120000-standalone-time-entries.down.sql");

async fn page(t: &Case, user: &str, path: &str, query: &str) -> Result<Value> {
    t.request(
        Some(user),
        Method::GET,
        &format!("{path}?{query}"),
        None,
        200,
    )
    .await
}
async fn add(t: &Case, path: &str, v: Value, status: u16) -> Result<Value> {
    t.request(Some(OWNER), Method::POST, path, Some(&v), status)
        .await
}
fn minutes(p: &Value) -> Vec<i64> {
    p["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["durationMinutes"].as_i64().unwrap())
        .collect()
}
async fn paged(t: &Case, actor: &str, path: &str, base: &str) -> Result<(Value, Value)> {
    let q = format!("{base}&limit=1");
    let first = page(t, actor, path, &q).await?;
    let cursor = first["nextCursor"].as_i64().unwrap();
    let second = page(t, actor, path, &format!("{q}&beforeId={cursor}")).await?;
    Ok((first, second))
}
reference_test!(half_open_range_and_credited_author, SETUP, |t| {
    let r = page(t, OWNER, REPORT, PERIOD).await?;
    assert_eq!(minutes(&r), [40, 20]);
    let item = &r["items"][0];
    for (k, v) in [
        ("userId", json!(2)),
        ("erpUserId", json!("88002")),
        ("serviceNumber", json!("time-member")),
        ("projectId", json!(1)),
        ("taskId", json!(1)),
        ("timeNormMinutes", Value::Null),
        ("columnStatus", Value::Null),
        ("taskTotalMinutes", json!(150)),
    ] {
        assert_eq!(item.get(k), Some(&v));
    }
});
reference_test!(task_total_beyond_period_and_cursor, SETUP, |t| {
    t.sql("UPDATE tasks SET time_norm_minutes=120;UPDATE board_columns SET status='completed'")
        .await?;
    let (a, b) = paged(t, MEMBER, REPORT, PERIOD).await?;
    for item in a["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(b["items"].as_array().unwrap())
    {
        assert_eq!(item["taskId"], 1);
        assert_eq!(item["timeNormMinutes"], 120);
        assert_eq!(item["columnStatus"], "completed");
        assert_eq!(item["taskTotalMinutes"], 150);
    }
    assert_eq!(minutes(&a)[0] + minutes(&b)[0], 60);
    assert_eq!(page(t, OUTSIDER, REPORT, PERIOD).await?["items"], json!([]));
});
reference_test!(other_employees_in_task_total, SETUP, |t| {
    t.sql(r#"INSERT INTO task_time_entries(task_id,user_id,duration_minutes,"createdAt") VALUES(1,1,50,'2026-09-01T10:00:00Z');
        UPDATE tasks SET time_norm_minutes=160;UPDATE board_columns SET status='archived'"#).await?;
    let r = page(t, OWNER, REPORT, PERIOD).await?;
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        assert_eq!(item["userId"], 2);
        assert_eq!(item["timeNormMinutes"], 160);
        assert_eq!(item["columnStatus"], "archived");
        assert_eq!(item["taskTotalMinutes"], 200);
    }
    assert_eq!(
        page(t, MEMBER, HISTORY, "limit=1").await?["totalMinutes"],
        200
    );
});
reference_test!(project_history_checks_membership, SETUP, |t| {
    assert_eq!(
        page(t, MEMBER, REPORT, PERIOD).await?["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(page(t, OUTSIDER, REPORT, PERIOD).await?["items"], json!([]));
});
reference_test!(pages_never_repeat, SETUP, |t| {
    let (a, b) = paged(t, OWNER, REPORT, PERIOD).await?;
    assert_eq!(minutes(&a)[0] + minutes(&b)[0], 60);
    assert_ne!(a["items"][0]["id"], b["items"][0]["id"]);
    assert_eq!(b.get("nextCursor"), Some(&Value::Null));
});
reference_test!(invalid_periods_and_limits, SETUP, |t| {
    for q in [
        "",
        "start=invalid&end=2026-10-25T21:00:00Z",
        "start=2026-10-25T21:00:00Z&end=2026-10-18T21:00:00Z",
        "start=2026-10-18T21:00:00Z&end=2027-01-01T00:00:00Z",
        &format!("{PERIOD}&limit=501"),
    ] {
        t.request(
            Some(OWNER),
            Method::GET,
            &format!("{REPORT}?{q}"),
            None,
            400,
        )
        .await?;
    }
});
reference_test!(archiving_task_retains_time, SETUP, |t| {
    t.sql(r#"UPDATE tasks SET "deletedAt"=now()"#).await?;
    assert_eq!(
        page(t, OWNER, REPORT, PERIOD).await?["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    t.sql(r#"UPDATE tasks SET "deletedAt"=null"#).await?;
});
reference_test!(archived_project_retains_history_for_members, SETUP, |t| {
    let before = page(t, OWNER, REPORT, PERIOD).await?;
    assert_eq!(minutes(&before), [40, 20]);
    assert_eq!(page(t, MEMBER, REPORT, PERIOD).await?, before);

    t.request(Some(OWNER), Method::DELETE, "/projects/1", None, 200)
        .await?;

    assert_eq!(page(t, OWNER, REPORT, PERIOD).await?, before);
    assert_eq!(page(t, MEMBER, REPORT, PERIOD).await?, before);
    assert_eq!(page(t, OUTSIDER, REPORT, PERIOD).await?["items"], json!([]));
});
reference_test!(empty_history_page_retains_total, SETUP, |t| {
    let first = page(t, OWNER, HISTORY, "limit=1").await?;
    assert_eq!(first["totalMinutes"], 150);
    assert_eq!(minutes(&first), [90]);
    assert_eq!(first["nextCursor"], first["items"][0]["id"]);
    let next = page(
        t,
        OWNER,
        HISTORY,
        &format!("limit=1&beforeId={}", first["nextCursor"]),
    )
    .await?;
    assert_eq!(next["totalMinutes"], 150);
    assert_eq!(minutes(&next), [40]);
    assert_eq!(
        page(t, OWNER, HISTORY, "beforeId=1").await?,
        json!({"items":[],"nextCursor":null,"totalMinutes":150})
    );
});
reference_test!(project_member_credit_and_actual_recorder, SETUP, |t| {
    let r = add(
        t,
        HISTORY,
        json!({"durationMinutes":75,"userId":2,"comment":"  Для участника  "}),
        201,
    )
    .await?;
    assert_eq!(r["taskId"], 1);
    assert_eq!(r["userId"], 2);
    assert_eq!(r["createdById"], 1);
    assert_eq!(r["durationMinutes"], 75);
    assert_eq!(r["comment"], "Для участника");
    assert_eq!(r["actor"]["id"], 2);
    let h = page(t, OWNER, HISTORY, "").await?;
    let row = h["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == r["id"])
        .unwrap();
    assert_eq!(row["userId"], 2);
    assert_eq!(row["createdById"], 1);
    assert_eq!(h["totalMinutes"], 225);
});
reference_test!(rejects_outsider_and_blocked_employee, SETUP, |t| {
    add(t, HISTORY, json!({"durationMinutes":30,"userId":3}), 400).await?;
    t.sql("UPDATE users SET ban=true WHERE id=2").await?;
    add(t, HISTORY, json!({"durationMinutes":30,"userId":2}), 400).await?;
    add(t, STANDALONE, json!({"durationMinutes":30,"userId":2}), 400).await?;
    t.sql("UPDATE users SET ban=false WHERE id=2").await?;
});
reference_test!(
    standalone_paging_and_migration_protect_records,
    SETUP,
    |t| {
        let now = chrono::Utc::now();
        let date = |n| {
            (now + chrono::Duration::seconds(n))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        let range = format!("start={}&end={}", date(-60), date(60));
        let mut created = vec![];
        for (body, actor) in [
            (json!({"durationMinutes":25}), 1),
            (
                json!({"durationMinutes":35,"userId":3,"comment":"Без задачи"}),
                3,
            ),
        ] {
            let r = add(t, STANDALONE, body, 201).await?;
            created.push(r["id"].clone());
            assert_eq!(r.get("taskId"), Some(&Value::Null));
            assert_eq!(r["userId"], actor);
            assert_eq!(r["createdById"], 1);
        }
        let (a, b) = paged(t, OWNER, STANDALONE, &range).await?;
        let first = &a["items"][0];
        assert_eq!(first["id"], created[1]);
        assert_eq!(first["userId"], 3);
        assert_eq!(first["actor"]["id"], 3);
        assert_eq!(first["serviceNumber"], "time-outsider");
        assert_eq!(b["items"][0]["id"], created[0]);
        assert_eq!(b.get("nextCursor"), Some(&Value::Null));
        assert_eq!(page(t, OWNER, REPORT, &range).await?["items"], json!([]));
        let error = t.sql(DOWN).await.unwrap_err();
        assert!(error.to_string().contains("Cannot roll back"), "{error}");
        assert_eq!(
            page(t, OWNER, STANDALONE, &range).await?["items"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
);
reference_test!(independent_entry_validation, SETUP, |t| {
    for body in [
        json!({"durationMinutes":0}),
        json!({"durationMinutes":1.5}),
        json!({"durationMinutes":10,"userId":-1}),
        json!({"durationMinutes":10,"userId":99999999}),
        json!({"durationMinutes":10,"createdById":3}),
        json!({"durationMinutes":10,"comment":"a".repeat(2001)}),
    ] {
        add(t, STANDALONE, body, 400).await?;
    }
    t.request(
        Some(OWNER),
        Method::GET,
        "/time-entries?start=2026-10-25T21:00:00Z&end=2026-10-18T21:00:00Z",
        None,
        400,
    )
    .await?;
});
reference_test!(legacy_inserts_and_reversible_migration, SETUP, |t| {
    let history = page(t, OWNER, HISTORY, "").await?;
    assert!(
        history["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["createdById"] == 2)
    );
    t.sql(UP).await?;
    t.sql(DOWN).await?;
    t.sql(UP).await?;
    assert_eq!(
        page(t, OWNER, REPORT, PERIOD).await?["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
});
