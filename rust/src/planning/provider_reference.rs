use super::*;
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
                    include_assigned: Some(true)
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
                    include_assigned: None
                }
            );
            Ok(WorkRead::Error("Forbidden", 403))
        },
    )
    .await
    .unwrap();
    assert_eq!(v, json!({"error":"Forbidden","status":403}));
}
