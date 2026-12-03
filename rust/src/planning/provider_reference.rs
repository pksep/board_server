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
