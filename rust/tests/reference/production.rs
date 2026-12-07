//! projects/tests/project-production.integration.spec.ts.
use super::*;
const SETUP: &str = concat!(
    include_str!("production.sql"),
    include_str!("../../migrations/20261117120000-add-project-production-visibility.up.sql"),
    include_str!("../../migrations/20261201120000-add-production-in-progress-columns.down.sql"),
    include_str!("../../migrations/20261201120000-add-production-in-progress-columns.up.sql"),
    include_str!("../../migrations/20261201120000-add-production-in-progress-columns.up.sql")
);
const OWNER: &str = "qa.prod-owner.token";
const MEMBER: &str = "qa.prod-member.token";
const OUTSIDER: &str = "qa.prod-outsider.token";

async fn create(t: &Case, v: Value) -> Result<Value> {
    t.request(Some(OWNER), Method::POST, "/projects", Some(&v), 201)
        .await
}
async fn enabled(t: &Case) -> Result<Value> {
    create(t,json!({"title":"Enabled production project","prefix":"ENABLEPRD","membersIds":[2],"showInProduction":true})).await
}
async fn read(t: &Case, actor: &str, id: i32) -> Result<Value> {
    t.request(
        Some(actor),
        Method::GET,
        &format!("/projects/{id}"),
        None,
        200,
    )
    .await
}
async fn update(t: &Case, actor: &str, id: i32, mut body: Value, status: u16) -> Result<Value> {
    body["id"] = json!(id);
    t.request(
        Some(actor),
        Method::PUT,
        &format!("/projects/{id}"),
        Some(&body),
        status,
    )
    .await
}
async fn board(t: &Case, project: i32, name: &str) -> Result<i32> {
    Ok(sqlx::query_scalar(r#"INSERT INTO boards(project_id,title,"createdAt","updatedAt") VALUES($1,$2,now(),now()) RETURNING id"#).bind(project).bind(name).fetch_one(&t.db).await?)
}
async fn column(t: &Case, board: i32, name: &str) -> Result<i32> {
    Ok(sqlx::query_scalar(r#"INSERT INTO board_columns(board_id,title,"createdAt","updatedAt") VALUES($1,$2,now(),now()) RETURNING id"#).bind(board).bind(name).fetch_one(&t.db).await?)
}

reference_test!(defaults_for_existing_and_new, SETUP, |t| {
    assert_eq!(read(t, OWNER, 1).await?["showInProduction"], false);
    let new = create(
        t,
        json!({"title":"Default production project","prefix":"DEFAULTPRD"}),
    )
    .await?;
    assert_eq!(new["showInProduction"], false);
    assert_eq!(new["productionInProgressColumnIds"], json!([]));
    assert!(
        sqlx::query_scalar::<_, Vec<i32>>(
            "SELECT production_in_progress_column_ids FROM projects WHERE id=1"
        )
        .fetch_one(&t.db)
        .await?
        .is_empty()
    );
});
reference_test!(visibility_after_rename_migration_and_updates, SETUP, |t| {
    let new = enabled(t).await?;
    let id = new["id"].as_i64().unwrap() as i32;
    assert_eq!(new["showInProduction"], true);
    assert_eq!(read(t, MEMBER, id).await?["showInProduction"], true);
    update(
        t,
        OWNER,
        id,
        json!({"title":"Renamed production project"}),
        200,
    )
    .await?;
    assert_eq!(read(t, OWNER, id).await?["showInProduction"], true);
    t.sql(include_str!(
        "../../migrations/20261117120000-add-project-production-visibility.up.sql"
    ))
    .await?;
    assert_eq!(read(t, OWNER, id).await?["showInProduction"], true);
    update(t, OWNER, id, json!({"showInProduction":false}), 200).await?;
    let list = t
        .request(Some(OWNER), Method::GET, "/projects", None, 200)
        .await?;
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap()["showInProduction"],
        false
    );
    update(t, OWNER, id, json!({"showInProduction":true}), 200).await?;
    assert_eq!(read(t, OWNER, id).await?["showInProduction"], true);
});
reference_test!(owner_only_management, SETUP, |t| {
    enabled(t).await?;
    update(t, MEMBER, 2, json!({"showInProduction":false}), 403).await?;
    update(t, OUTSIDER, 2, json!({"showInProduction":false}), 404).await?;
    assert_eq!(read(t, OWNER, 2).await?["showInProduction"], true);
});
reference_test!(
    production_columns_and_task_permission_references,
    SETUP,
    |t| {
        enabled(t).await?;
        let own = board(t, 2, "Rules").await?;
        let col = column(t, own, "Allowed").await?;
        let foreign = board(t, 1, "Other").await?;
        let other = column(t, foreign, "Other").await?;
        let rules = json!({"assignee":{"moveToColumnIds":[col],"moveFromColumnIds":[],"canEditAttributes":true},"controller":{"canEditAttributes":false},"otherMember":{"moveFromColumnIds":[col],"moveToColumnIds":null},"createRules":[{"userIds":[2],"columnIds":[col]}]});
        update(
            t,
            OWNER,
            2,
            json!({"productionInProgressColumnIds":[col]}),
            200,
        )
        .await?;
        update(
            t,
            OWNER,
            2,
            json!({"productionInProgressColumnIds":[other]}),
            400,
        )
        .await?;
        assert_eq!(
            read(t, MEMBER, 2).await?["productionInProgressColumnIds"],
            json!([col])
        );
        update(t, MEMBER, 2, json!({"taskPermissions":rules}), 403).await?;
        assert_eq!(
            update(t, OWNER, 2, json!({"taskPermissions":rules}), 200).await?["taskPermissions"],
            rules
        );
        update(
            t,
            OWNER,
            2,
            json!({"taskPermissions":{"otherMember":{"moveToColumnIds":[other]}}}),
            400,
        )
        .await?;
        update(
            t,
            OWNER,
            2,
            json!({"taskPermissions":{"createRules":[{"userIds":[3],"columnIds":[col]}]}}),
            400,
        )
        .await?;
        assert_eq!(read(t, OWNER, 2).await?["taskPermissions"], rules);
        assert_eq!(
            update(t, OWNER, 2, json!({"taskPermissions":null}), 200)
                .await?
                .get("taskPermissions"),
            Some(&Value::Null)
        );
    }
);
reference_test!(validate_board_scopes_and_columns, SETUP, |t| {
    enabled(t).await?;
    let a = board(t, 2, "Policy board").await?;
    let b = board(t, 2, "Another board").await?;
    let foreign = board(t, 1, "Foreign board").await?;
    let own = column(t, a, "Own column").await?;
    let other = column(t, b, "Another column").await?;
    let rules = json!({"controller":{"canEditAttributes":false},"boards":[{"boardId":a,"responsible":{"moveToColumnIds":[own]},"createRules":[{"userIds":[1],"columnIds":[own]}]},{"boardId":b}]});
    update(t, OWNER, 2, json!({"taskPermissions":rules}), 200).await?;
    assert_eq!(read(t, OWNER, 2).await?["taskPermissions"], rules);
    for scopes in [
        json!([{"boardId":foreign}]),
        json!([{"boardId":a},{"boardId":a}]),
        json!([{"boardId":a,"controller":{"moveFromColumnIds":[other]}}]),
        json!([{"boardId":a,"createRules":[{"userIds":[1],"columnIds":[other]}]}]),
    ] {
        update(
            t,
            OWNER,
            2,
            json!({"taskPermissions":{"boards":scopes}}),
            400,
        )
        .await?;
    }
    assert_eq!(read(t, OWNER, 2).await?["taskPermissions"], rules);
});
reference_test!(creator_lists_remove_departed_member, SETUP, |t| {
    enabled(t).await?;
    let b = board(t, 2, "Creator list").await?;
    update(t,OWNER,2,json!({"taskPermissions":{"createUserIds":[1,2],"boards":[{"boardId":b,"createUserIds":[2]}]}}),200).await?;
    update(
        t,
        OWNER,
        2,
        json!({"taskPermissions":{"boards":[{"boardId":b,"createUserIds":[3]}]}}),
        400,
    )
    .await?;
    assert_eq!(
        update(t, OWNER, 2, json!({"membersIds":[]}), 200).await?["taskPermissions"],
        json!({"createUserIds":[1],"boards":[{"boardId":b,"createUserIds":[]}]})
    );
});
