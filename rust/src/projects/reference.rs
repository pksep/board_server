use super::*;
#[test]
fn nested_permissions_identify_invalid_property() {
    for rules in [
        json!({"controller":{"canEditAttributes":"yes"}}),
        json!({"responsible":{"moveFromColumnIds":[1,1]}}),
        json!({"assignee":{"moveToColumnIds":["2"]}}),
        json!({"otherMember":{"moveToColumnIds":["2"]}}),
        json!({"createRules":[{"userIds":[1],"columnIds":[0]}]}),
        json!({"boards":[{"boardId":0}]}),
        json!({"boards":[{"boardId":1,"controller":{"canEditAttributes":"yes"}}]}),
        json!({"boards":[{"boardId":1,"otherMember":{"canEditAttributes":"yes"}}]}),
        json!({"createUserIds":[1,1]}),
        json!({"boards":[{"boardId":1,"createUserIds":["1"]}]}),
    ] {
        assert_eq!(
            validate_permissions(&rules, |_| true, |_| true, |_, _| true)
                .unwrap_err()
                .field,
            "taskPermissions"
        );
        assert!(properties(&json!({"id":2,"taskPermissions":rules})).is_err());
    }
}
#[test]
fn production_flag_accepts_only_booleans() {
    for flag in [true, false] {
        properties(&json!({"title":"Validated project","prefix":"VALPRD","showInProduction":flag}))
            .unwrap();
        properties(&json!({"id":1,"showInProduction":flag})).unwrap();
    }
    for invalid in [json!("yes"), json!("false"), json!(1), json!({})] {
        let body = json!({"id":1,"showInProduction":invalid});
        assert_eq!(
            production_visibility(&body).unwrap_err().field,
            "showInProduction"
        );
        assert!(properties(&body).is_err());
    }
}
#[test]
fn internal_project_preserves_production_visibility() {
    let body = json!({"title":"План производства","prefix":"PRD","showInProduction":true});
    properties(&body).unwrap();
    assert_eq!(production_visibility(&body).unwrap(), Some(true));
}
#[test]
fn internal_project_rejects_invalid_member_ids() {
    let body = json!({"title":"План производства","prefix":"PRD","membersIds":[1,0,1]});
    assert!(matches!(
        properties(&body),
        Err(ApiError(StatusCode::BAD_REQUEST, _))
    ));
}
