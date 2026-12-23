use super::*;
use crate::reference_db::db_case;
#[tokio::test]
async fn discover_work_and_resources() {
    let items = vec![json!({"taskId":7,"title":"Work","timeNormMinutes":90})];
    let expected = items.clone();
    let response = read_with(
        json!({"resourceId":12,"taskIds":[],"includeAssigned":true}),
        |work| async move {
            assert_eq!(
                work,
                Work {
                    resource_id: 12,
                    task_ids: vec![],
                    actor_erp_id: None,
                    include_assigned: Some(true),
                    executor_list: None,
                }
            );
            Ok(WorkRead::Items(items))
        },
    )
    .await
    .unwrap();
    assert_eq!(response, json!({"items":expected}));
    assert_eq!(resources(&[12]), json!({"resourceIds":[12]}));
}
#[tokio::test]
async fn discovery_excludes_permission_requests() {
    for input in [
        json!({"resourceId":12,"taskIds":[7],"actorErpId":1,"includeAssigned":true}),
        json!({"resourceId":12,"taskIds":[]}),
        json!({"resourceId":12,"taskIds":[7],"includeAssigned":null}),
    ] {
        let result = read_with(input, |_| async {
            panic!("invalid request reached task service")
        })
        .await
        .unwrap();
        assert_eq!(result["status"], 400);
    }
}
#[tokio::test]
async fn explicit_task_access_error_preserved() {
    let v = read_with(
        json!({"resourceId":12,"taskIds":[7],"actorErpId":1}),
        |work| async move {
            assert_eq!(
                work,
                Work {
                    resource_id: 12,
                    task_ids: vec![7],
                    actor_erp_id: Some(1),
                    include_assigned: None,
                    executor_list: None,
                }
            );
            Ok(WorkRead::Error("Forbidden", 403))
        },
    )
    .await
    .unwrap();
    assert_eq!(v, json!({"error":"Forbidden","status":403}));
}

#[tokio::test]
async fn includes_zero_minute_tasks_only_when_executor_list_requested() {
    let item = json!({"taskId":7,"title":"Без нормы","timeNormMinutes":0});
    let expected = item.clone();
    let result = read_with(
        json!({"resourceId":12,"taskIds":[],"includeAssigned":true,"executorList":"all"}),
        |work| async move {
            assert_eq!(work.executor_list, Some(ExecutorList::Scope("all".into())));
            Ok(WorkRead::Items(vec![item]))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        json!({"items":[expected],"executorListIncluded":true})
    );
    let invalid = read_with(
        json!({"resourceId":12,"taskIds":[7],"actorErpId":1,"executorList":"all"}),
        |_| async { panic!("unauthorized discovery reached the service") },
    )
    .await
    .unwrap();
    assert_eq!(invalid["status"], 400);
}

db_case!(
    personal_dates_leave_card_and_other_assignees_unchanged,
    include_str!("../../tests/reference/gantt.sql"),
    |db| {
        sqlx::query("UPDATE users SET erp_id=(id+10)::text WHERE id IN (1,2)")
            .execute(db)
            .await?;
        for (resource_id, start) in [(11, "2026-10-01T06:00:00Z"), (12, "2026-10-01T08:00:00Z")] {
            assert!(
                apply_dates(
                    db,
                    json!({
                        "resourceId":resource_id,"version":"2",
                        "tasks":[{"taskId":1,"startTime":start}]
                    })
                )
                .await
                .is_ok()
            );
        }
        assert!(
            apply_dates(db, json!({"resourceId":12,"version":"1","tasks":[]}))
                .await
                .is_ok()
        );
        let starts = || {
            sqlx::query_scalar::<_, Option<i64>>(
                "SELECT extract(epoch FROM production_start_date)::bigint FROM task_assignees
             WHERE task_id=1 ORDER BY user_id",
            )
            .fetch_all(db)
        };
        assert_eq!(
            starts().await?,
            [
                crate::time::parse_date("2026-10-01T06:00:00Z").map(|date| date.timestamp()),
                crate::time::parse_date("2026-10-01T08:00:00Z").map(|date| date.timestamp()),
            ]
        );
        assert!(
            apply_dates(db, json!({"resourceId":11,"version":"3","tasks":[]}))
                .await
                .is_ok()
        );
        assert_eq!(
            starts().await?,
            [
                None,
                crate::time::parse_date("2026-10-01T08:00:00Z").map(|date| date.timestamp()),
            ]
        );
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT start_date='2026-10-01'::timestamptz AND due_date='2026-10-04'::timestamptz
             FROM tasks WHERE id=1"
            )
            .fetch_one(db)
            .await?
        );
    }
);

db_case!(
    includes_queued_task_when_its_norm_becomes_positive,
    include_str!("../../tests/reference/gantt.sql"),
    |db| {
        sqlx::raw_sql(
            r#"
            UPDATE users SET erp_id='12' WHERE id=2;
            INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt")
            VALUES(1,2,now(),now());
            UPDATE tasks SET time_norm_minutes=NULL WHERE id=1;
        "#,
        )
        .execute(db)
        .await?;

        let assigned = json!({"resourceId":12,"taskIds":[],"includeAssigned":true});
        assert!(crate::resource_ids(db).await?.is_empty());
        assert_eq!(read(db, assigned.clone()).await?["items"], json!([]));

        sqlx::query("UPDATE tasks SET time_norm_minutes=120 WHERE id=1")
            .execute(db)
            .await?;
        assert_eq!(crate::resource_ids(db).await?, vec![12]);
        let works = read(db, assigned.clone()).await?;
        assert_eq!(works["items"].as_array().unwrap().len(), 1);
        assert_eq!(works["items"][0]["taskId"], 1);
        assert_eq!(works["items"][0]["timeNormMinutes"], 120);
        let planned = read(db, json!({"resourceId":12,"taskIds":[1]})).await?;
        assert_eq!(planned["items"], works["items"]);

        sqlx::query("UPDATE tasks SET column_id=3 WHERE id=1")
            .execute(db)
            .await?;
        assert!(crate::resource_ids(db).await?.is_empty());
        assert_eq!(read(db, assigned.clone()).await?["items"], json!([]));

        sqlx::raw_sql(r#"
            UPDATE tasks SET column_id=1 WHERE id=1;
            UPDATE projects SET show_in_production=true, production_in_progress_column_ids=ARRAY[2] WHERE id=1;
        "#).execute(db).await?;
        assert!(crate::resource_ids(db).await?.is_empty());
        assert_eq!(read(db, assigned).await?["items"], json!([]));
    }
);

db_case!(
    executor_list_preserves_assignment_and_explicit_selection,
    include_str!("../../tests/reference/gantt.sql"),
    |db| {
        sqlx::raw_sql(r#"
        UPDATE users SET erp_id='12' WHERE id=2;
        INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,2,now(),now());
        UPDATE tasks SET time_norm_minutes=60 WHERE id=2;
    "#).execute(db).await?;
        for (list, selected, expected) in [
            (None, vec![], vec![2]),
            (Some(json!([])), vec![], vec![2]),
            (Some(json!("all")), vec![], vec![1, 2]),
            (Some(json!([1, 3])), vec![], vec![1, 2]),
            (Some(json!([1, 3])), vec![1, 3], vec![1]),
        ] {
            let mut request =
                json!({"resourceId":12,"taskIds":selected,"includeAssigned":selected.is_empty()});
            if let Some(ref list) = list {
                request["executorList"] = list.clone();
            }
            let response = read(db, request).await?;
            assert_eq!(
                response.get("executorListIncluded").is_some(),
                list.is_some()
            );
            let rows = response["items"].as_array().unwrap();
            assert_eq!(
                rows.iter()
                    .map(|r| r["taskId"].as_i64().unwrap())
                    .collect::<Vec<_>>(),
                expected
            );
            for row in rows {
                assert_eq!(
                    row["timeNormMinutes"],
                    if row["taskId"] == 1 { 0 } else { 60 }
                );
            }
        }
        for invalid in [
            Value::Null,
            json!("selected"),
            json!({}),
            json!([0]),
            json!([1.5]),
            json!(vec![1; 10001]),
        ] {
            let result = read(
                db,
                json!({"resourceId":12,"taskIds":[1],"executorList":invalid}),
            )
            .await?;
            assert_eq!(result["status"], 400);
        }
    }
);
