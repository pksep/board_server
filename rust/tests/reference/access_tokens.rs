//! auth/tests/access-token.service.spec.ts.
use super::upstream::Reply;
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
const SETUP: &str = include_str!("access-tokens.sql");
const LEGACY: &str = "legacy-erp-token";

fn central() -> String {
    format!(
        "{}.payload.signature",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","kid":"test-key"}"#)
    )
}
fn user() -> Value {
    json!({"id":42,"login":"ivanov","initial":"Иванов И.И.","tabel":"0042","role":"Engineer"})
}
async fn check(t: &Case, token: &str, status: u16) -> Result<Value> {
    t.request(
        None,
        Method::POST,
        "/auth/check",
        Some(&json!({"token":token})),
        status,
    )
    .await
}
fn answer(t: &Case, path: &'static str, status: u16, data: Value) {
    t.upstream
        .respond(move |req| (req.path == path).then(|| Reply::Json(status, data.clone())))
}
async fn snapshot(t: &Case) -> Result<Vec<Value>> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(u) FROM users u ORDER BY id")
            .fetch_all(&t.db)
            .await?,
    )
}
fn local(r: &Value) {
    assert_eq!(r["ok"], true);
    assert_eq!(
        r["user"],
        json!({"id":17,"erpId":"42","login":"ivanov","initial":"Иванов И.И.","serviceNumber":"0042","role":"Engineer"})
    );
}

reference_test!(central_audience_and_existing_identity, SETUP, |t| {
    let before = snapshot(t).await?;
    let mut profile = user();
    profile["image"] = json!("");
    profile["role"] = json!({"id":2,"name":"Engineer"});
    answer(
        t,
        "/auth/introspect",
        200,
        json!({"active":true,"user":profile}),
    );
    let token = central();
    local(&check(t, &token, 201).await?);
    let calls = t.upstream.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path, "/auth/introspect");
    assert_eq!(calls[0].body, json!({"token":token,"audience":"board"}));
    assert_eq!(snapshot(t).await?, before);
});

/// Removing the repository table makes even an attempted identity lookup on rejection observable.
async fn reject(t: &Case, token: &str, status: u16) -> Result<()> {
    t.sql("ALTER TABLE users RENAME TO unexpected_identity_lookup")
        .await?;
    check(t, token, status).await?;
    Ok(())
}
reference_test!(check_service_delegates_to_shared_auth, SETUP, |t| {
    answer(t, "/api/auth/check", 200, json!({"ok":true,"user":user()}));
    let body = check(t, "central-token", 201).await?;
    local(&body);
    let calls = t.upstream.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body, json!({"token":"central-token"}));
});

reference_test!(central_revoked, SETUP, |t| {
    answer(t, "/auth/introspect", 200, json!({"active":false}));
    reject(t, &central(), 401).await?;
});
reference_test!(central_offline_never_falls_back, SETUP, |t| {
    t.upstream.respond(|_| Some(Reply::Offline));
    check(t, &central(), 503).await?;
    let calls = t.upstream.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path, "/auth/introspect");
});
reference_test!(central_error_is_unavailable, SETUP, |t| {
    answer(
        t,
        "/auth/introspect",
        503,
        json!({"error":"database unavailable"}),
    );
    reject(t, &central(), 503).await?;
});
macro_rules! accepted {($name:ident,$code:literal)=>{reference_test!($name,SETUP,|t|{
    answer(t,"/api/auth/check",$code,json!({"ok":true,"user":user()}));local(&check(t,LEGACY,201).await?);
    let calls=t.upstream.calls();assert_eq!(calls.len(),1);assert_eq!(calls[0].path,"/api/auth/check");assert_eq!(calls[0].body,json!({"token":LEGACY}));
});};}
accepted!(erp_200, 200);
accepted!(erp_201, 201);
accepted!(erp_202, 202);
accepted!(erp_299, 299);
macro_rules! rejected {
    ($name:ident,$code:literal,$data:expr,$status:literal) => {
        reference_test!($name, SETUP, |t| {
            answer(t, "/api/auth/check", $code, $data);
            reject(t, LEGACY, $status).await?;
        });
    };
}
// HTTP treats 199 as an interim response. Its original adapter-level assertion is in auth::response_reference.
rejected!(
    erp_300,
    300,
    json!({"ok":true,"user":{"id":42,"tabel":"0042"}}),
    503
);
rejected!(
    erp_302,
    302,
    json!({"ok":true,"user":{"id":42,"tabel":"0042"}}),
    503
);
rejected!(
    erp_403,
    403,
    json!({"ok":true,"user":{"id":42,"tabel":"0042"}}),
    503
);
rejected!(
    erp_500,
    500,
    json!({"ok":true,"user":{"id":42,"tabel":"0042"}}),
    503
);
rejected!(
    erp_503,
    503,
    json!({"ok":true,"user":{"id":42,"tabel":"0042"}}),
    503
);
rejected!(null_body, 201, Value::Null, 503);
rejected!(missing_ok, 201, json!({"user":{"id":42}}), 503);
rejected!(missing_user, 201, json!({"ok":true}), 503);
rejected!(
    invalid_id,
    201,
    json!({"ok":true,"user":{"id":"invalid"}}),
    503
);
rejected!(erp_denied, 201, json!({"ok":false}), 401);
rejected!(
    erp_banned,
    201,
    json!({"ok":true,"user":{"id":42,"ban":true}}),
    401
);
rejected!(no_content, 204, Value::Null, 503);
reference_test!(expired_erp_session, SETUP, |t| {
    answer(t, "/api/auth/check", 401, json!({"message":"Unauthorized"}));
    reject(t, "expired-erp-token", 401).await?;
});
async fn bind_number(t: &Case, old: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE users SET erp_id=$1 WHERE id=17")
        .bind(old)
        .execute(&t.db)
        .await?;
    let mut profile = user();
    profile["role"] = json!({"name":"Engineer"});
    answer(
        t,
        "/auth/introspect",
        200,
        json!({"active":true,"user":profile}),
    );
    local(&check(t, &central(), 201).await?);
    let rows = snapshot(t).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], 17);
    assert_eq!(rows[0]["erp_id"], "42");
    Ok(())
}
reference_test!(bind_legacy_board_number, SETUP, |t| {
    bind_number(t, None).await?;
});
reference_test!(conflicting_identities_are_separate, SETUP, |t| {
    t.sql(
        r#"UPDATE users SET service_number='old-number' WHERE id=17;
        INSERT INTO users(id,erp_id,login,initial,service_number,ban,role,"createdAt","updatedAt")
        VALUES(18,'old','ivanov','Иванов И.И.','0042',false,'Engineer',now(),now())"#,
    )
    .await?;
    let before = snapshot(t).await?;
    answer(
        t,
        "/auth/introspect",
        200,
        json!({"active":true,"user":{"id":42,"login":"ivanov","tabel":"0042"}}),
    );
    check(t, &central(), 409).await?;
    assert_eq!(snapshot(t).await?, before);
});
reference_test!(replace_old_erp_id_from_verified_authority, SETUP, |t| {
    bind_number(t, Some("old-erp-id")).await?;
});
