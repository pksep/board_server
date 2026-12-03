use super::*;
use crate::auth::Auth;
use crate::reference_db::db_case;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request as HttpRequest};
use tower::ServiceExt;
macro_rules! url_case {
    ($name:ident,$original:expr,$current:expr,$expected:expr) => {
        #[test]
        fn $name() {
            let original: Option<Value> = $original;
            let current: Option<Value> = $current;
            assert_eq!(
                request_url(
                    original.as_ref().and_then(Value::as_str),
                    current.as_ref().and_then(Value::as_str)
                ),
                $expected
            );
        }
    };
}
url_case!(
    fallback_sse,
    None,
    Some(json!("/api/sse-events")),
    Some("/api/sse-events")
);
url_case!(
    null_original_uses_projects,
    Some(Value::Null),
    Some(json!("/api/projects")),
    Some("/api/projects")
);
url_case!(both_missing, None, None, None);
url_case!(
    numeric_original_and_null_url,
    Some(json!(42)),
    Some(Value::Null),
    None
);
async fn guarded(
    db: &sqlx::PgPool,
    central: bool,
    path: &str,
    cookie: Option<&str>,
) -> anyhow::Result<Response> {
    let auth = Auth::isolated(
        central.then(|| "http://127.0.0.1:1".into()),
        None,
        "synthetic-board-key",
    );
    let app = App::isolated(db, auth).await?;
    let router = Router::new()
        .route("/api/sse-events", get(|| async { "ok" }))
        .route("/api/boards", get(|| async { "ok" }))
        .route_layer(middleware::from_fn_with_state(app, authenticated));
    let mut req = HttpRequest::get(path);
    if let Some(s) = cookie {
        req = req.header(header::COOKIE, s);
    }
    Ok(router.oneshot(req.body(Body::empty())?).await?)
}
db_case!(legacy_sse_fallback_allowed, "", |db| {
    assert!(legacy_stream(false, None, Some("/api/sse-events")));
    assert_eq!(
        guarded(db, false, "/api/sse-events", None).await?.status(),
        200
    );
});
macro_rules! missing {
    ($name:ident,$raw:expr) => {
        db_case!($name, "", |db| {
            let raw: Option<Value> = $raw;
            let url = raw.as_ref().and_then(Value::as_str);
            assert!(!legacy_stream(false, url, url));
            let auth = Auth::isolated(None, None, "test-only");
            assert_eq!(
                auth.session(db, &HeaderMap::new()).await.err().unwrap().0,
                401
            );
        });
    };
}
missing!(undefined_url_normal_auth, None);
missing!(null_url_normal_auth, Some(Value::Null));
#[tokio::test]
async fn centralized_guard_selects_session_and_clears_cookie() {
    let router =
        Router::new()
            .route(
                "/api/boards",
                get(|Extension(s): User| async move {
                    Json(json!({"id":s.id,"selected":s.access_token}))
                }),
            )
            .route_layer(middleware::from_fn(|req: Request, next: Next| async move {
                let headers = req.headers();
                assert_eq!(
                    crate::auth::candidates(headers, None).unwrap(),
                    ["new-auth"]
                );
                assert_eq!(
                    crate::auth::cookie_values(headers, "board_token"),
                    ["old-board"]
                );
                let tokens = crate::auth::candidates(headers, None).unwrap();
                let session = Auth::selected_session(
                    7,
                    tokens[0].clone(),
                    &crate::auth::cookie_values(headers, "board_token"),
                );
                with_session(req, next, Ok(session), std::time::Instant::now()).await
            }));
    let r = router
        .oneshot(
            HttpRequest::get("/api/boards")
                .header(
                    header::COOKIE,
                    "board_token=old-board; access_token=new-auth",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .starts_with("board_token=; Path=/; Max-Age=0")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&to_bytes(r.into_body(), 2048).await.unwrap()).unwrap(),
        json!({"id":7,"selected":"new-auth"})
    );
}
db_case!(central_rejects_board_cookie_only, "", |db| {
    assert_eq!(
        guarded(db, true, "/api/boards", Some("board_token=old-board"))
            .await?
            .status(),
        401
    );
});
db_case!(central_sse_requires_auth, "", |db| {
    assert_eq!(
        guarded(db, true, "/api/sse-events", None).await?.status(),
        401
    );
});
