//! account-switch.integration.spec.ts. Only the external ERP is replaced.
use super::upstream::{Call, Reply};
use super::*;
use crate::support::SECRET;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use reqwest::header::{HeaderMap, SET_COOKIE};
use sha2::{Digest, Sha256};

const SETUP: &str = r#"
INSERT INTO users(erp_id,login,initial,service_number,role,"createdAt","updatedAt") VALUES
('42001','Account QA A','Account QA A','account-qa-A','-',now(),now()),
('42002','Account QA B','Account QA B','account-qa-B','-',now(),now());
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES
('Only A','QASESSA',1,now(),now()),('Only B','QASESSB',2,now(),now());
"#;
const DIRECTORY: &str = "/api/users/list/true/false";
const CHECK: &str = "/api/auth/check";

fn account(which: &str) -> Value {
    json!({"id":if which=="A"{"42001"}else{"42002"},"login":format!("Account QA {which}"),"initial":format!("Account QA {which}"),"tabel":format!("account-qa-{which}"),"role":"-","ban":false})
}
fn configure(
    t: &Case,
    directory: Value,
    lookup: impl Fn(&str) -> Option<Value> + Send + Sync + 'static,
) {
    t.upstream.respond(move |c| match c.path.as_str() {
        DIRECTORY => Some(Reply::Json(200, directory.clone())),
        CHECK => Some(Reply::Json(
            201,
            match lookup(c.body["token"].as_str().unwrap()) {
                Some(user) => json!({"ok":true,"user":user}),
                None => json!({"ok":false}),
            },
        )),
        _ => None,
    })
}
fn default_user(token: &str) -> Option<Value> {
    if token.starts_with("erp-A") {
        Some(account("A"))
    } else if token == "erp-B" {
        Some(account("B"))
    } else {
        None
    }
}
fn defaults(t: &Case) {
    configure(t, json!([]), default_user)
}
fn user(t: &Case, profile: Value) {
    configure(t, json!([]), move |_| Some(profile.clone()))
}
fn calls(t: &Case, path: &str) -> Vec<Call> {
    t.upstream
        .calls()
        .into_iter()
        .filter(|c| c.path == path)
        .collect()
}
fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn sign(claims: Value) -> String {
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(SECRET.as_bytes()),
    )
    .unwrap()
}
fn token_a() -> String {
    sign(json!({"id":1,"erpTokenHash":hash("erp-A")}))
}
fn claims(s: &str) -> Value {
    let mut v = Validation::new(Algorithm::HS256);
    v.required_spec_claims.clear();
    decode::<Value>(s, &DecodingKey::from_secret(SECRET.as_bytes()), &v)
        .unwrap()
        .claims
}
struct Response {
    status: u16,
    body: Value,
    headers: HeaderMap,
}
impl Response {
    fn ids(&self) -> Vec<i64> {
        assert_eq!(self.status, 200, "{}", self.body);
        self.body
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_i64().unwrap())
            .collect()
    }
    fn token(&self) -> &str {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .find_map(|v| v.to_str().unwrap().strip_prefix("board_token="))
            .unwrap()
            .split(';')
            .next()
            .unwrap()
    }
}
async fn get(t: &Case, path: &str, access: Option<&str>, board: Option<&str>) -> Result<Response> {
    let mut cookies = vec![];
    if let Some(v) = access {
        cookies.push(format!("access_token={v}"))
    }
    if let Some(v) = board {
        cookies.push(format!("board_token={v}"))
    }
    let r = t
        .http
        .get(format!("{}/api{path}", t.server.address))
        .header("origin", "https://board.test")
        .header("cookie", cookies.join("; "))
        .send()
        .await?;
    let status = r.status().as_u16();
    let headers = r.headers().clone();
    let body = r.json().await?;
    Ok(Response {
        status,
        body,
        headers,
    })
}
async fn list(t: &Case, access: Option<&str>, board: Option<&str>) -> Result<Response> {
    get(t, "/projects", access, board).await
}
async fn count(t: &Case) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&t.db)
        .await?)
}
async fn legacy(t: &Case, suffix: &str, banned: bool, number: Option<&str>) -> Result<String> {
    let number = number
        .map(str::to_owned)
        .unwrap_or_else(|| format!("00-legacy-{suffix}"));
    sqlx::query(r#"INSERT INTO users(login,initial,service_number,role,ban,"createdAt","updatedAt") VALUES($1,$1,$2,'-',$3,now(),now())"#)
        .bind(format!("Legacy {suffix}")).bind(&number).bind(banned).execute(&t.db).await?;
    sqlx::query(r#"INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES($1,$2,3,now(),now())"#)
        .bind(format!("Legacy {suffix}")).bind(format!("QL{suffix}")).execute(&t.db).await?;
    Ok(number)
}
async fn identity(t: &Case, id: i32) -> Result<(Option<String>, bool)> {
    Ok(sqlx::query_as("SELECT erp_id,ban FROM users WHERE id=$1")
        .bind(id)
        .fetch_one(&t.db)
        .await?)
}
async fn owner(t: &Case, id: i32) -> Result<i32> {
    Ok(
        sqlx::query_scalar("SELECT created_by_id FROM projects WHERE id=$1")
            .bind(id)
            .fetch_one(&t.db)
            .await?,
    )
}

legacy_case!(backfill_employee_without_grant, SETUP, |t| {
    let employee = json!({"id":9900042,"tabel":"old-erp-0042","login":"Never signed into Board"});
    let rows = || {
        sqlx::query_as::<_, (i32, String)>("SELECT id,role FROM users WHERE erp_id='9900042'")
            .fetch_all(&t.db)
    };
    assert!(rows().await?.is_empty());
    configure(
        t,
        json!([employee,{"id":"42001","tabel":"account-qa-A","login":"Account QA A"}]),
        default_user,
    );
    let r = get(t, "/users/list", Some("erp-A"), None).await?;
    assert_eq!(r.status, 200);
    let imported = rows().await?;
    assert_eq!(imported.len(), 1);
    assert!(
        r.body
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["id"] == imported[0].0
                && u["serviceNumber"] == employee["tabel"]
                && u["login"] == employee["login"])
    );
    assert_eq!(imported[0].1, "-");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM project_members WHERE user_id=$1")
            .bind(imported[0].0)
            .fetch_one(&t.db)
            .await?,
        0
    );
    assert_eq!(owner(t, 1).await?, 1);
    assert_eq!(calls(t, CHECK)[0].body, json!({"token":"erp-A"}));
    let directory = calls(t, DIRECTORY);
    assert_eq!(directory[0].headers["cookie"], "access_token=erp-A");
    assert_eq!(directory[0].headers["compress"], "no-compress");
    assert_eq!(
        get(t, "/users/list", Some("erp-A"), None).await?.status,
        200
    );
    assert_eq!(rows().await?.len(), 1);
});
legacy_case!(preserved_projects_on_201, SETUP, |t| {
    defaults(t);
    assert_eq!(list(t, Some("erp-A"), None).await?.ids(), [1]);
    let users = get(t, "/users/list", Some("erp-A"), None).await?;
    assert_eq!(users.status, 200);
    assert!(
        users
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["id"] == 1 && u["serviceNumber"] == "account-qa-A")
    );
    assert_eq!(calls(t, CHECK).len(), 2);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users WHERE erp_id='42001'")
            .fetch_one(&t.db)
            .await?,
        1
    );
    assert_eq!(owner(t, 1).await?, 1);
});
legacy_case!(switch_a_b_a, SETUP, |t| {
    defaults(t);
    let a = list(t, Some("erp-A"), None).await?;
    assert_eq!(a.ids(), [1]);
    let b = list(t, Some("erp-B"), Some(a.token())).await?;
    assert_eq!(b.ids(), [2]);
    let again = list(t, Some("erp-A"), Some(b.token())).await?;
    assert_eq!(again.ids(), [1]);
    let claim = claims(again.token());
    assert_eq!(claim["erpTokenHash"], hash("erp-A"));
    assert_ne!(claim["erpTokenHash"], "erp-A");
});
legacy_case!(unchanged_session_fast_path, SETUP, |t| {
    defaults(t);
    let a = list(t, Some("erp-A"), Some(&token_a())).await?;
    assert_eq!(a.ids(), [1]);
    assert!(calls(t, CHECK).is_empty());
    assert!(!a.headers.contains_key(SET_COOKIE));
});
legacy_case!(unbound_board_cookie_migrates, SETUP, |t| {
    defaults(t);
    let b = list(t, Some("erp-B"), Some(&sign(json!({"id":1})))).await?;
    assert_eq!(b.ids(), [2]);
    assert_eq!(claims(b.token())["id"], 2);
});
legacy_case!(logout_leaves_no_access, SETUP, |t| {
    defaults(t);
    assert_eq!(list(t, None, Some(&token_a())).await?.status, 401);
    assert!(calls(t, CHECK).is_empty());
});
legacy_case!(rejected_login_no_fallback, SETUP, |t| {
    defaults(t);
    assert_eq!(
        list(t, Some("invalid-erp"), Some(&token_a())).await?.status,
        401
    );
    assert_eq!(calls(t, CHECK).len(), 1);
});
legacy_case!(refreshed_token_same_user, SETUP, |t| {
    defaults(t);
    let a = list(t, Some("erp-A-refreshed"), Some(&token_a())).await?;
    assert_eq!(a.ids(), [1]);
    assert_eq!(claims(a.token())["erpTokenHash"], hash("erp-A-refreshed"));
});
legacy_case!(previous_project_hidden, SETUP, |t| {
    defaults(t);
    assert_eq!(
        get(t, "/projects/1", Some("erp-B"), Some(&token_a()))
            .await?
            .status,
        404
    );
});
legacy_case!(blocked_central_user, SETUP, |t| {
    user(
        t,
        json!({"id":"42003","login":"blocked","tabel":"account-qa-blocked","ban":true}),
    );
    assert_eq!(
        list(t, Some("erp-blocked"), Some(&token_a())).await?.status,
        401
    );
});
legacy_case!(existing_owner_linked_once, SETUP, |t| {
    let number = legacy(t, "RESTORE", false, None).await?;
    let before = count(t).await?;
    user(
        t,
        json!({"id":"42004","login":"Verified legacy owner","initial":"Verified legacy owner","tabel":number,"role":"-","ban":false}),
    );
    let r = list(t, Some("erp-legacy-cookie"), None).await?;
    assert_eq!(r.ids(), [3]);
    assert_eq!(claims(r.token())["id"], 3);
    let users = get(t, "/users/list", Some("erp-legacy-cookie"), Some(r.token())).await?;
    assert_eq!(users.status, 200);
    assert!(
        users
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == 3 && v["login"] == "Verified legacy owner")
    );
    assert_eq!(count(t).await?, before);
    assert_eq!(identity(t, 3).await?.0.as_deref(), Some("42004"));
    assert_eq!(owner(t, 3).await?, 3);
    assert_eq!(calls(t, CHECK).len(), 1);
});
legacy_case!(inferred_number_cannot_claim_owner, SETUP, |t| {
    let number = legacy(t, "INFERRED", false, Some("42005")).await?;
    user(
        t,
        json!({"id":number,"login":"Different identity","ban":false}),
    );
    assert_eq!(list(t, Some("erp-no-tabel"), None).await?.status, 401);
    assert!(identity(t, 3).await?.0.is_none());
});
legacy_case!(existing_erp_number_owned_by_another_user, SETUP, |t| {
    user(
        t,
        json!({"id":"42006","login":"Different identity","tabel":"account-qa-B","ban":false}),
    );
    assert_eq!(
        list(t, Some("erp-number-conflict-cookie"), None)
            .await?
            .status,
        401
    );
    assert_eq!(identity(t, 2).await?.0.as_deref(), Some("42002"));
    assert_eq!(owner(t, 2).await?, 2);
});
async fn blocked_legacy(t: &Case, suffix: &str, local: bool, erp: bool) -> Result<()> {
    let number = legacy(t, suffix, local, None).await?;
    user(
        t,
        json!({"id":if local{"42007"}else{"42008"},"login":"Blocked legacy account","tabel":number,"ban":erp}),
    );
    assert_eq!(
        list(t, Some(&format!("erp-blocked-{suffix}")), None)
            .await?
            .status,
        401
    );
    assert_eq!(identity(t, 3).await?, (None, local));
    Ok(())
}
legacy_case!(local_ban, SETUP, |t| {
    blocked_legacy(t, "LOCALBAN", true, false).await?;
});
legacy_case!(erp_ban, SETUP, |t| {
    blocked_legacy(t, "ERPBAN", false, true).await?;
});
legacy_case!(parallel_requests_one_identity, SETUP, |t| {
    let number = legacy(t, "PARALLEL", false, None).await?;
    let before = count(t).await?;
    user(
        t,
        json!({"id":"42009","login":"Parallel legacy owner","tabel":number,"role":"-","ban":false}),
    );
    let cookie = Some("erp-legacy-parallel-cookie");
    let (p, u) = tokio::try_join!(list(t, cookie, None), get(t, "/users/list", cookie, None))?;
    assert_eq!(p.ids(), [3]);
    assert_eq!(u.status, 200);
    assert_eq!(claims(u.token())["id"], 3);
    assert_eq!(claims(p.token())["id"], 3);
    assert_eq!(count(t).await?, before);
});
legacy_case!(concurrent_claims_are_exclusive, SETUP, |t| {
    let number = legacy(t, "CONFLICT", false, None).await?;
    configure(t, json!([]), move |token| {
        Some(
            json!({"id":if token=="erp-claim-first"{"42010"}else{"42011"},"login":"Concurrent identity","tabel":number,"role":"-","ban":false}),
        )
    });
    let (first, second) = tokio::try_join!(
        list(t, Some("erp-claim-first"), None),
        list(t, Some("erp-claim-second"), None)
    )?;
    let mut statuses = [first.status, second.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 401]);
    assert!(matches!(
        identity(t, 3).await?.0.as_deref(),
        Some("42010" | "42011")
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM users WHERE service_number='00-legacy-CONFLICT'"
        )
        .fetch_one(&t.db)
        .await?,
        1
    );
});
