use super::*;
use crate::{
    http::{App, authenticated},
    reference_db::db_case,
};
use anyhow::{Result, ensure};
use aws_lc_rs::{
    rand::SystemRandom,
    rsa::{KeyPair, KeySize},
    signature::{KeyPair as _, RSA_PKCS1_SHA256},
};
use axum::{
    Extension, Json, Router,
    extract::State,
    middleware,
    routing::{get, post},
};
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
static KEY: LazyLock<KeyPair> = LazyLock::new(|| KeyPair::generate(KeySize::Rsa2048).unwrap());
const SETUP: &str = r#"INSERT INTO users(id,erp_id,service_number,login,initial,"createdAt","updatedAt") VALUES(7,'42','0042','user-42','User 42',now(),now());"#;
fn issue(env: &str, seconds: i64, audience: &str) -> String {
    let h = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","kid":"test-key","typ":"JWT"}"#);
    let payload = json!({"sub":"42","sid":format!("{env}-session"),"iss":format!("https://{env}.example.test"),"aud":audience,"exp":chrono::Utc::now().timestamp()+seconds});
    let data = format!("{h}.{}", URL_SAFE_NO_PAD.encode(payload.to_string()));
    let mut sig = vec![0u8; KEY.public_modulus_len()];
    KEY.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        data.as_bytes(),
        &mut sig,
    )
    .unwrap();
    format!("{data}.{}", URL_SAFE_NO_PAD.encode(sig))
}
#[derive(Clone)]
struct Issuer {
    env: &'static str,
    offline: Arc<AtomicBool>,
    legacy: Arc<AtomicUsize>,
}
async fn introspect(State(s): State<Issuer>, Json(b): Json<Value>) -> (StatusCode, Json<Value>) {
    if s.offline.load(Ordering::SeqCst) {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
    }
    let mut v = Validation::new(Algorithm::RS256);
    v.leeway = 0;
    v.set_issuer(&[format!("https://{}.example.test", s.env)]);
    v.set_audience(&[b["audience"].as_str().unwrap_or("")]);
    let active = b["audience"] == "board"
        && jsonwebtoken::decode::<Value>(
            b["token"].as_str().unwrap_or(""),
            &DecodingKey::from_rsa_der(KEY.public_key().as_ref()),
            &v,
        )
        .is_ok();
    (
        StatusCode::OK,
        Json(json!({"active":active,"user":{"id":42,"tabel":"0042"}})),
    )
}
async fn protected(Extension(s): Extension<Session>, headers: HeaderMap) -> Json<Value> {
    let expected = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    Json(
        json!({"id":s.id,"consistentCredential":expected.is_none_or(|token|s.access_token.as_deref()==Some(token))}),
    )
}
struct Environment {
    auth: Auth,
    issuer: Issuer,
    base: String,
    client: reqwest::Client,
    jobs: tokio::task::JoinSet<std::io::Result<()>>,
}
impl Environment {
    async fn new(db: &PgPool, env: &'static str) -> Result<Self> {
        let issuer = Issuer {
            env,
            offline: Default::default(),
            legacy: Default::default(),
        };
        let mut jobs = tokio::task::JoinSet::new();
        let authority = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", authority.local_addr()?);
        let api = Router::new()
            .route("/auth/introspect", post(introspect))
            .fallback(|State(s): State<Issuer>| async move {
                s.legacy.fetch_add(1, Ordering::SeqCst);
                StatusCode::UNAUTHORIZED
            })
            .with_state(issuer.clone());
        jobs.spawn(async move { axum::serve(authority, api).await });
        let auth = Auth::isolated(Some(url.clone()), Some(url), "test-only");
        let app = App::isolated(db, auth.clone()).await?;
        let router = Router::new()
            .route("/projects", get(protected))
            .route("/tasks/personal", get(protected))
            .route("/activity/task-feed", get(protected))
            .route_layer(middleware::from_fn_with_state(app, authenticated));
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", tcp.local_addr()?);
        jobs.spawn(async move { axum::serve(tcp, router).await });
        Ok(Self {
            auth,
            issuer,
            base,
            client: Auth::http_client()?,
            jobs,
        })
    }
    async fn check(
        &self,
        path: &str,
        cookies: &[&str],
        bearer: Option<&str>,
        status: u16,
    ) -> Result<()> {
        let mut req = self.client.get(format!("{}{path}", self.base)).header(
            "cookie",
            cookies
                .iter()
                .map(|s| format!("access_token={s}"))
                .collect::<Vec<_>>()
                .join("; "),
        );
        if let Some(b) = bearer {
            req = req.bearer_auth(b);
        }
        let r = req.send().await?;
        ensure!(
            r.status() == status,
            "expected {status}, got {}",
            r.status()
        );
        if status == 200 {
            assert_eq!(
                r.json::<Value>().await?,
                json!({"id":7,"consistentCredential":true})
            );
        }
        Ok(())
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        self.jobs.abort_all();
    }
}
async fn identity_state(db: &PgPool) -> Result<Value> {
    Ok(
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(u) ORDER BY id) FROM users u")
            .fetch_one(db)
            .await?,
    )
}
macro_rules! isolation {
    ($name:ident,$local:literal,$foreign:literal) => {
        db_case!($name, SETUP, |db| {
            let s = Environment::new(db, $local).await?;
            let local = issue($local, 300, "board");
            let other = issue($foreign, 300, "board");
            for path in ["/projects", "/tasks/personal", "/activity/task-feed"] {
                s.check(path, &[&other, &local], None, 200).await?;
                s.check(path, &[&local, &other], None, 200).await?;
                s.check(path, &[&other], None, 401).await?;
            }
        });
    };
}
isolation!(dev_after_prod, "dev", "prod");
isolation!(prod_after_dev, "prod", "dev");
macro_rules! refreshed {
    ($name:ident,$local:literal,$foreign:literal) => {
        db_case!($name, SETUP, |db| {
            let s = Environment::new(db, $local).await?;
            let expired = issue($local, -1, "board");
            let foreign = issue($foreign, -1, "board");
            let fresh = issue($local, 600, "board");
            for pair in [[&foreign, &fresh], [&fresh, &foreign], [&expired, &fresh]] {
                s.check("/tasks/personal", &[pair[0], pair[1]], None, 200)
                    .await?;
            }
            s.check(
                "/projects",
                &[&expired, &issue($foreign, 300, "board")],
                None,
                401,
            )
            .await?;
        });
    };
}
refreshed!(dev_refreshed_cookie, "dev", "prod");
refreshed!(prod_refreshed_cookie, "prod", "dev");
db_case!(bearer_precedence, SETUP, |db| {
    let s = Environment::new(db, "dev").await?;
    let dev = issue("dev", 300, "board");
    let prod = issue("prod", 300, "board");
    s.check("/projects", &[&prod], Some(&dev), 200).await?;
    s.check("/projects", &[&dev], Some(&prod), 401).await?;
});
db_case!(malformed_cookie_without_legacy_lookup, SETUP, |db| {
    let s = Environment::new(db, "dev").await?;
    let dev = issue("dev", 300, "board");
    s.check("/projects", &["invalid", &dev], None, 200).await?;
    s.check("/projects", &[&dev, "invalid"], None, 200).await?;
    assert_eq!(s.issuer.legacy.load(Ordering::SeqCst), 0);
});
db_case!(invalid_claims_without_identity_write, SETUP, |db| {
    let s = Environment::new(db, "dev").await?;
    let before = identity_state(db).await?;
    let mut wrong = issue("dev", 300, "board");
    wrong.truncate(wrong.len() - 10);
    wrong.push_str("AAAAAAAAAA");
    for token in [issue("dev", 300, "erp"), issue("dev", -1, "board"), wrong] {
        s.check("/activity/task-feed", &[&token], None, 401).await?;
    }
    assert_eq!(identity_state(db).await?, before);
});
db_case!(ambiguous_local_sessions, SETUP, |db| {
    let s = Environment::new(db, "dev").await?;
    let dev = issue("dev", 300, "board");
    let before = identity_state(db).await?;
    s.check("/projects", &[&dev, &issue("dev", 600, "board")], None, 401)
        .await?;
    assert_eq!(identity_state(db).await?, before);
    s.check("/projects", &[&dev, &dev], None, 200).await?;
});
db_case!(socket_retains_selected_identity, SETUP, |db| {
    let s = Environment::new(db, "dev").await?;
    let dev = issue("dev", 300, "board");
    let mut h = HeaderMap::new();
    h.insert(
        header::COOKIE,
        format!(
            "access_token={}; access_token={dev}",
            issue("prod", 300, "board")
        )
        .parse()?,
    );
    let session = s.auth.socket_session(db, &h).await?;
    assert_eq!(session.id, 7);
    assert_eq!(session.access_token.as_deref(), Some(dev.as_str()));
    assert_eq!(s.auth.revalidate_socket(db, &session, &h).await?, 7);
});
db_case!(authority_outage_preserves_identity, SETUP, |db| {
    let s = Environment::new(db, "dev").await?;
    s.issuer.offline.store(true, Ordering::SeqCst);
    let before = identity_state(db).await?;
    s.check(
        "/projects",
        &[&issue("prod", 300, "board"), &issue("dev", 300, "board")],
        None,
        503,
    )
    .await?;
    assert_eq!(identity_state(db).await?, before);
});
