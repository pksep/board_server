use super::*;
use crate::reference_db::db_case;

db_case!(
    unchanged_profile_does_not_wait_for_identity_writers,
    "",
    |db| {
        let profile = json!({"id":42,"tabel":"0042","login":"Ada","initial":"A.","role":"member","image":"avatar"});
        let original = sync_user(db, profile.clone(), true).await?;
        let mut writer = db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('board:auth:erp:42',0))")
            .execute(&mut *writer)
            .await?;
        sqlx::query("SELECT id FROM users WHERE erp_id='42' FOR UPDATE")
            .execute(&mut *writer)
            .await?;
        let unchanged =
            tokio::time::timeout(Duration::from_secs(2), sync_user(db, profile.clone(), true))
                .await??;
        assert_eq!(unchanged, original);
        writer.rollback().await?;

        let mut changed = profile;
        changed["image"] = Value::Null;
        changed["role"] = json!("manager");
        assert_eq!(sync_user(db, changed, true).await?["role"], "manager");
        let image: Option<String> = sqlx::query_scalar("SELECT image FROM users WHERE erp_id='42'")
            .fetch_one(db)
            .await?;
        assert!(image.is_none());
    }
);

/// The legacy transport double can supply a final 199 response even though HTTP servers cannot.
#[tokio::test]
async fn informational_status_with_valid_body() {
    let body = json!({"ok":true,"user":{"id":42,"tabel":"0042"}});
    let response = axum::http::Response::builder()
        .status(199)
        .body(reqwest::Body::from(body.to_string()))
        .unwrap();
    assert_eq!(
        Auth::verified_response(response.into(), false)
            .await
            .unwrap_err()
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}
