use super::*;
const NOV_START: &str = "2026-11-06T00:00:00Z";
const NOV_END: &str = "2026-11-08T00:00:00Z";
async fn november(t: &Case, token: Option<&str>, ids: &str) -> Result<Value> {
    work(t, token, ids, NOV_START, NOV_END, "").await
}
async fn set_norm(t: &Case) -> Result<()> {
    t.sql("UPDATE tasks SET time_norm_minutes=60 WHERE id=1")
        .await
}
async fn status(t: &Case, s: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE board_columns SET status=$1 WHERE id=1")
        .bind(s)
        .execute(&t.db)
        .await?;
    Ok(())
}
async fn archive(t: &Case, table: &str, archived: bool) -> Result<()> {
    let when = if archived { "now()" } else { "NULL" };
    t.sql(&format!(
        r#"UPDATE {table} SET "deletedAt"={when} WHERE id=1"#
    ))
    .await
}
reference_test!(bulk_norms_and_archive_rules, SETUP, |t| {
    let users = "970002,970003";
    identities(t, 970002, 970003).await?;
    member(t, 1).await?;
    member(t, 2).await?;
    t.sql("UPDATE tasks SET start_date='2026-11-06',due_date='2026-11-07T23:59:59Z',time_norm_minutes=60 WHERE id=1; UPDATE tasks SET start_date='2026-11-08',due_date='2026-11-08T12:00Z',time_norm_minutes=30 WHERE id=2").await?;
    let r = november(t, OWNER, users).await?;
    assert_eq!(fields(&r, "executorId"), [json!(970002), json!(970003)]);
    for row in r.as_array().unwrap() {
        assert_eq!(row["taskId"], 1);
        assert_eq!(row["timeNormMinutes"], 60);
        assert_eq!(row["projectId"], 1);
        assert_eq!(row["projectName"], "Gantt QA");
        assert!(row.get("description").is_none());
    }
    assert_eq!(november(t, OWNER, "").await?, r);
    assert_eq!(
        item(&executor(t, OWNER, 970002, "").await?, 1)["attributesOwnerOnly"],
        true
    );
    t.sql("UPDATE boards SET members_ids='[1]'").await?;
    assert_eq!(
        november(t, OWNER, users).await?.as_array().unwrap().len(),
        2
    );
    t.sql("UPDATE boards SET members_ids=NULL;UPDATE users SET ban=true WHERE id=2")
        .await?;
    assert_eq!(
        november(t, OWNER, users).await?.as_array().unwrap().len(),
        1
    );
    t.sql("UPDATE users SET ban=false WHERE id=2;DELETE FROM project_members WHERE user_id=2")
        .await?;
    let hidden = november(t, OUTSIDER, users).await?;
    assert_eq!(hidden, november(t, OWNER, users).await?);
    assert_eq!(fields(&hidden, "executorId"), [json!(970002)]);
    for s in ["completed", "in_review", "archived"] {
        status(t, Some(s)).await?;
        assert_eq!(november(t, OWNER, users).await?, json!([]));
    }
    status(t, Some("queued")).await?;
    assert_eq!(
        november(t, OWNER, users).await?.as_array().unwrap().len(),
        1
    );
    for table in ["tasks", "board_columns", "boards", "projects"] {
        archive(t, table, true).await?;
        assert_eq!(november(t, OWNER, users).await?, json!([]));
        archive(t, table, false).await?;
    }
});
reference_test!(separate_calendar_pages, SETUP, |t| {
    let erp = 990001;
    prepare(t, erp).await?;
    t.sql("UPDATE boards SET members_ids='[1]';UPDATE tasks SET start_date='2026-11-11T21:00Z',due_date='2026-11-27T21:00Z',time_norm_minutes=2640 WHERE id=1").await?;
    // Exercise the project membership check for the outsider alone. Task 2 already
    // has that assignment, so the original calendar fixture keeps both tasks intact.
    t.request(
        OWNER,
        Method::PUT,
        "/tasks/2",
        Some(&json!({"assigneeIds":[2]})),
        200,
    )
    .await?;
    for (a, b) in [
        ("2026-11-09T21:00:00Z", "2026-11-23T21:00:00Z"),
        ("2026-11-23T21:00:00Z", "2026-12-07T21:00:00Z"),
    ] {
        for filter in ["", "990001"] {
            let v = work(t, OWNER, filter, a, b, "").await?;
            assert_eq!(fields(&v, "taskId"), [json!(1)]);
            let r = &v[0];
            assert_eq!(r["executorId"], erp);
            assert_eq!(r["projectId"], 1);
            assert_eq!(r["projectName"], "Gantt QA");
            assert_eq!(r["timeNormMinutes"], 2640);
        }
    }
    assert_eq!(item(&executor(t, OWNER, erp, "").await?, 1)["projectId"], 1);
});
reference_test!(active_debt_and_later_pages, SETUP, |t| {
    let erp = 995001;
    prepare(t, erp).await?;
    t.sql("UPDATE tasks SET start_date='2026-11-01T09:00Z',due_date='2026-11-02T18:00Z',time_norm_minutes=NULL WHERE id=1; UPDATE tasks SET start_date='2026-11-10',due_date='2026-11-12T18:00Z',time_norm_minutes=30 WHERE id=2").await?;
    let a = "2026-11-10T00:00:00Z";
    let b = "2026-11-24T00:00:00Z";
    let debt = "debtBefore=2026-11-10T00:00:00Z";
    let v = work(t, OWNER, "995001", a, b, "").await?;
    assert_eq!(fields(&v, "taskId"), [json!(2)]);
    assert_eq!(v[0]["isDebt"], false);
    let v = work(t, OWNER, "995001", a, b, debt).await?;
    assert_eq!(fields(&v, "taskId"), [json!(1), json!(2)]);
    assert_eq!(fields(&v, "isDebt"), [json!(true), json!(false)]);
    assert_eq!(
        fields(
            &work(t, OWNER, "995001", b, "2026-12-08T00:00:00Z", debt).await?,
            "taskId"
        ),
        [json!(1)]
    );
    for s in ["completed", "in_review", "archived"] {
        status(t, Some(s)).await?;
        assert_eq!(
            fields(&work(t, OWNER, "995001", a, b, debt).await?, "taskId"),
            [json!(2)]
        );
    }
    status(t, Some("queued")).await?;
    archive(t, "tasks", true).await?;
    assert_eq!(
        fields(&work(t, OWNER, "995001", a, b, debt).await?, "taskId"),
        [json!(2)]
    );
    archive(t, "tasks", false).await?;
    t.sql("UPDATE users SET ban=true WHERE id=2").await?;
    assert_eq!(work(t, OWNER, "995001", a, b, debt).await?, json!([]));
});
async fn invalid_queries(
    t: &Case,
    ids: &str,
    start: &str,
    end: &str,
    overrides: Vec<(&str, String)>,
) -> Result<()> {
    for (key, value) in overrides {
        let mut url = reqwest::Url::parse("http://localhost/tasks/executor-workload")?;
        for (k, v) in [("erpUserIds", ids), ("start", start), ("end", end)] {
            url.query_pairs_mut()
                .append_pair(k, if k == key { &value } else { v });
        }
        if key == "debtBefore" {
            url.query_pairs_mut().append_pair(key, &value);
        }
        t.request(
            OWNER,
            Method::GET,
            &format!("{}?{}", url.path(), url.query().unwrap()),
            None,
            400,
        )
        .await?;
    }
    t.request(
        None,
        Method::GET,
        &format!("/tasks/executor-workload?erpUserIds={ids}&start={start}&end={end}"),
        None,
        401,
    )
    .await?;
    Ok(())
}
fn batch(start: i32, count: i32) -> String {
    (start..start + count)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",")
}
reference_test!(bulk_invalid_filters, SETUP, |t| {
    invalid_queries(
        t,
        "71,72",
        NOV_START,
        NOV_END,
        vec![
            ("erpUserIds", "".into()),
            ("erpUserIds", "0".into()),
            ("erpUserIds", "abc".into()),
            ("erpUserIds", "1.5".into()),
            ("erpUserIds", batch(1, 501)),
            ("start", "bad".into()),
            ("debtBefore", "bad".into()),
            ("debtBefore", "2026-11-07T00:00:00Z".into()),
            ("end", NOV_START.into()),
            ("end", "2026-11-05T00:00:00Z".into()),
            ("end", "2027-01-01T00:00:00Z".into()),
        ],
    )
    .await?;
});
reference_test!(unique_workload_assignments_and_subtasks, SETUP, |t| {
    identities(t, 700001, 700002).await?;
    member(t, 1).await?;
    member(t, 2).await?;
    t.sql(r#"UPDATE tasks SET time_norm_minutes=CASE id WHEN 1 THEN 60 WHEN 2 THEN 90 ELSE 120 END;
 INSERT INTO tasks(title,task_number,column_id,parent_task_id,created_by_id,start_date,due_date,time_norm_minutes,"createdAt","updatedAt") VALUES('Workload subtask',52,1,3,1,'2026-10-02',NULL,30,now(),now());
 INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(4,2,now(),now()),(1,2,now(),now());"#).await?;
    let r = standard(t, "700001,700002,700002", "").await?;
    assert_eq!(r.as_array().unwrap().len(), 4);
    for (i, id) in [(0, 700001), (1, 700002)] {
        assert_eq!(
            r[i],
            json!({"executorId":id,"taskId":1,"projectId":1,"projectName":"Gantt QA","startDate":"2026-10-01T00:00:00.000Z","dueDate":"2026-10-04T00:00:00.000Z","timeNormMinutes":60,"isDebt":false})
        );
    }
    for (i, id, norm) in [(2, 2, 90), (3, 4, 30)] {
        assert_eq!(r[i]["executorId"], 700002);
        assert_eq!(r[i]["taskId"], id);
        assert_eq!(r[i]["timeNormMinutes"], norm);
    }
    assert!(r[3]["dueDate"].is_null());
});
reference_test!(mapping_membership_and_ban, SETUP, |t| {
    identities(t, 1, 700003).await?;
    set_norm(t).await?;
    assert_eq!(standard(t, "700003", "").await?, json!([]));
    member(t, 2).await?;
    let expected = standard(t, "700003", "").await?;
    assert_eq!(expected.as_array().unwrap().len(), 1);
    // A reader outside project membership can use the production workload view.
    assert_eq!(
        work(
            t,
            Some("qa.nonmember.token"),
            "700003",
            "2026-10-01T00:00:00Z",
            "2026-10-05T00:00:00Z",
            ""
        )
        .await?,
        expected
    );
    assert_eq!(standard(t, "2", "").await?, json!([]));
    t.sql("DELETE FROM project_members WHERE user_id=2").await?;
    assert_eq!(
        work(
            t,
            OUTSIDER,
            "700003",
            "2026-10-01T00:00:00Z",
            "2026-10-05T00:00:00Z",
            ""
        )
        .await?,
        json!([])
    );
    member(t, 2).await?;
    for s in ["[]", "[2]"] {
        sqlx::query("UPDATE boards SET members_ids=$1::text::jsonb")
            .bind(s)
            .execute(&t.db)
            .await?;
        assert_eq!(standard(t, "700003", "").await?, expected);
    }
    t.sql("UPDATE users SET ban=true WHERE id=2").await?;
    assert_eq!(standard(t, "700003", "").await?, json!([]));
});
reference_test!(production_visible_only, SETUP, |t| {
    prepare(t, 700007).await?;
    set_norm(t).await?;
    let q = "onlyProductionProjects=true";
    assert_eq!(standard(t, "700007", q).await?, json!([]));
    t.sql("UPDATE projects SET show_in_production=true").await?;
    assert_eq!(standard(t, "700007", q).await?.as_array().unwrap().len(), 1);
    t.sql("UPDATE projects SET show_in_production=false")
        .await?;
    assert_eq!(standard(t, "700007", q).await?, json!([]));
    assert_eq!(
        standard(t, "700007", "").await?.as_array().unwrap().len(),
        1
    );
});
reference_test!(half_open_either_date_and_norm, SETUP, |t| {
    prepare(t, 700004).await?;
    t.sql("UPDATE tasks SET time_norm_minutes=60,start_date='2026-09-30T23:59:59Z',due_date='2026-10-01' WHERE id=1").await?;
    assert_eq!(
        standard(t, "700004", "").await?.as_array().unwrap().len(),
        1
    );
    t.sql("UPDATE tasks SET start_date='2026-10-05',due_date=NULL WHERE id=1")
        .await?;
    assert_eq!(standard(t, "700004", "").await?, json!([]));
    t.sql("UPDATE tasks SET start_date='2026-10-01' WHERE id=1")
        .await?;
    assert_eq!(
        standard(t, "700004", "").await?.as_array().unwrap().len(),
        1
    );
    for s in ["completed", "in_review", "archived"] {
        status(t, Some(s)).await?;
        assert_eq!(standard(t, "700004", "").await?, json!([]));
    }
    status(t, None).await?;
    assert_eq!(
        standard(t, "700004", "").await?.as_array().unwrap().len(),
        1
    );
    t.sql("UPDATE tasks SET time_norm_minutes=NULL WHERE id=1")
        .await?;
    assert_eq!(standard(t, "700004", "").await?, json!([]));
});
reference_test!(archive_at_each_level, SETUP, |t| {
    prepare(t, 700005).await?;
    set_norm(t).await?;
    for tbl in ["tasks", "board_columns", "boards", "projects"] {
        assert_eq!(
            standard(t, "700005", "").await?.as_array().unwrap().len(),
            1
        );
        archive(t, tbl, true).await?;
        assert_eq!(standard(t, "700005", "").await?, json!([]));
        archive(t, tbl, false).await?;
    }
});
reference_test!(full_batch_and_invalid_boundaries, SETUP, |t| {
    let a = "2026-11-08T19:00:00.000Z";
    let b = "2026-11-22T19:00:00.000Z";
    invalid_queries(
        t,
        "700006",
        a,
        b,
        vec![
            ("erpUserIds", "".into()),
            ("erpUserIds", "0".into()),
            ("erpUserIds", "abc".into()),
            ("erpUserIds", "1.5".into()),
            ("erpUserIds", batch(1, 251)),
            ("start", "".into()),
            ("start", "2026-02-30T00:00:00Z".into()),
            ("end", "invalid".into()),
            ("end", a.into()),
            ("end", "2026-11-01T00:00:00Z".into()),
        ],
    )
    .await?;
    assert_eq!(standard(t, &batch(710000, 250), "").await?, json!([]));
});
