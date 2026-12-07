use super::socket_fixture::*;
use super::*;
use crate::http::{ApiError, ApiResult};
use crate::reference_db::db_case;
use anyhow::Result;
use axum::http::{HeaderMap, StatusCode, header};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
const SETUP: &str = r#"INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") SELECT n,'User '||n,'User '||n,n::text,now(),now() FROM unnest(ARRAY[1,7,8])n;
 INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(3,'Project','WSP',7,now(),now());
 INSERT INTO boards(id,title,project_id,"createdAt","updatedAt") VALUES(2,'Board',3,now(),now());"#;

#[derive(Default)]
struct Authority {
    revoked: AtomicBool,
    checked: Mutex<Vec<String>>,
    handshake: Mutex<Vec<String>>,
    blocked: AtomicBool,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl SocketAuth for Authority {
    fn central_enabled(&self) -> bool {
        true
    }
    async fn connect(&self, _db: &PgPool, h: &HeaderMap) -> ApiResult<Session> {
        self.handshake.lock().unwrap().push(
            h.get(header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .into(),
        );
        if self.blocked.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        let t = crate::auth::candidates(h, None)?
            .into_iter()
            .next()
            .ok_or(ApiError(StatusCode::UNAUTHORIZED, "Missing token"))?;
        let id = match t.as_str() {
            "new-auth" => 8,
            "central" | "active" | "revoked" => 7,
            _ => return Err(ApiError(StatusCode::UNAUTHORIZED, "Invalid token")),
        };
        Ok(Session {
            id,
            cookie: None,
            access_token: Some(t),
        })
    }
    async fn revalidate(&self, _db: &PgPool, s: &Session, _: &HeaderMap) -> ApiResult<i32> {
        let t = s.access_token.as_deref().unwrap();
        self.checked.lock().unwrap().push(t.into());
        if self.revoked.load(Ordering::SeqCst) && matches!(t, "revoked" | "central") {
            Err(ApiError(StatusCode::UNAUTHORIZED, "revoked"))
        } else {
            Ok(s.id)
        }
    }
}
async fn host(db: &PgPool, auth: Arc<dyn SocketAuth>) -> Result<Host> {
    let (layer, rt) = Realtime::with_auth(db.clone(), auth, "/socket.io".into());
    Host::start(rt, layer).await
}
fn member(h: &Host, room: &str) -> Vec<i32> {
    h.rt.io
        .of("/board")
        .unwrap()
        .within(room.to_owned())
        .sockets()
        .iter()
        .filter_map(|s| s.extensions.get::<Session>().map(|s| s.id))
        .collect()
}
db_case!(personal_and_general_activity_signals, SETUP, |db| {
    let h = host(db, Arc::new(legacy())).await?;
    let mut client = h.ready_user(7).await?;
    h.rt.activity(&[7], true, None).await;
    assert_eq!(
        client.drained(2).await?,
        [json!(["activity:changed",{"readOnly":true}])]
    );
    h.rt.activity(&[7], false, None).await;
    assert_eq!(
        client.drained(2).await?,
        [
            json!(["activity:changed"]),
            json!(["activity:general-changed"])
        ]
    );
    h.rt.activity(&[], false, None).await;
    assert_eq!(
        client.drained(2).await?,
        [json!(["activity:general-changed"])]
    );
    h.rt.activity(&[7], false, 42).await;
    assert_eq!(
        client.drained(2).await?,
        [
            json!(["activity:changed",{"eventId":42}]),
            json!(["activity:general-changed",{"eventId":42}])
        ]
    );
    h.close().await;
});
db_case!(device_revocation_disconnects, SETUP, |db| {
    let a = Arc::new(Authority::default());
    let h = host(db, a.clone()).await?;
    let mut c = h.socket("access_token=central").await?;
    c.expect("activity:ready").await?;
    a.revoked.store(true, Ordering::SeqCst);
    h.rt.revalidate_connections().await;
    assert_eq!(*a.checked.lock().unwrap(), ["central"]);
    c.expect("auth:revoked").await?;
    assert!(c.next().await?.is_none());
    h.close().await;
});
async fn filter(db: &PgPool, users: &[i32], read: bool) -> Result<()> {
    let auth = Arc::new(Authority::default());
    let h = host(db, auth.clone()).await?;
    let mut active = h.socket("access_token=active").await?;
    active.expect("activity:ready").await?;
    let mut revoked = h.socket("access_token=revoked").await?;
    revoked.expect("activity:ready").await?;
    auth.revoked.store(true, Ordering::SeqCst);
    h.rt.activity(users, read, 42).await;
    let mut expected = vec![];
    if !users.is_empty() {
        expected.push(json!([
            "activity:changed",
            if read {
                json!({"readOnly":true})
            } else {
                json!({"eventId":42})
            }
        ]));
    }
    if !read {
        expected.push(json!(["activity:general-changed",{"eventId":42}]));
    }
    assert_eq!(active.drained(2).await?, expected);
    revoked.expect("auth:revoked").await?;
    assert!(revoked.next().await?.is_none());
    h.close().await;
    Ok(())
}
db_case!(revoked_excluded_from_personal_and_general, SETUP, |db| {
    filter(db, &[7], false).await?;
});
db_case!(revoked_excluded_from_general, SETUP, |db| {
    filter(db, &[], false).await?;
});
db_case!(revoked_excluded_from_read_signal, SETUP, |db| {
    filter(db, &[7], true).await?;
});
db_case!(bound_board_token_joins_user_room, SETUP, |db| {
    let h = host(db, Arc::new(legacy())).await?;
    let mut c = h
        .socket(&format!(
            "access_token=erp-token; board_token={}",
            board_cookie(7, "erp-token")
        ))
        .await?;
    c.expect("activity:ready").await?;
    assert_eq!(member(&h, "user:7"), [7]);
    h.close().await;
});
async fn rejected(db: &PgPool, auth: Auth, raw: &str) -> Result<()> {
    let h = host(db, Arc::new(auth)).await?;
    let mut c = h.socket(raw).await?;
    assert!(c.next().await?.is_none());
    assert!(member(&h, "user:7").is_empty());
    assert!(member(&h, "user:8").is_empty());
    h.close().await;
    Ok(())
}
db_case!(invalid_board_token_never_maps_erp_id, SETUP, |db| {
    rejected(
        db,
        legacy(),
        &format!(
            "board_token=board-token; access_token={}",
            board_cookie(8, "editor")
        ),
    )
    .await?;
});
db_case!(old_board_with_different_erp_cookie, SETUP, |db| {
    rejected(
        db,
        legacy(),
        &format!(
            "board_token={}; access_token=erp-B",
            board_cookie(7, "erp-A")
        ),
    )
    .await?;
});
db_case!(old_board_without_erp_cookie, SETUP, |db| {
    rejected(
        db,
        legacy(),
        &format!("board_token={}", board_cookie(7, "erp-A")),
    )
    .await?;
});
db_case!(invalid_dev_session_rejected, SETUP, |db| {
    rejected(
        db,
        legacy().development_fixture(),
        "board_token=old-token; access_token=erp-B",
    )
    .await?;
});
db_case!(development_login_without_cookies, SETUP, |db| {
    let h = host(db, Arc::new(legacy().development_fixture())).await?;
    let mut c = h.socket("").await?;
    c.expect("activity:ready").await?;
    assert_eq!(member(&h, "user:1"), [1]);
    h.close().await;
});
db_case!(disconnect_without_valid_session, SETUP, |db| {
    rejected(db, legacy(), "board_token=invalid-token").await?;
});
db_case!(central_uses_selected_access_token, SETUP, |db| {
    let a = Arc::new(Authority::default());
    let h = host(db, a.clone()).await?;
    let raw = "board_token=old-board; access_token=new-auth";
    let mut c = h.socket(raw).await?;
    c.expect("activity:ready").await?;
    assert_eq!(member(&h, "user:8"), [8]);
    assert_eq!(*a.handshake.lock().unwrap(), [raw]);
    h.close().await;
});
db_case!(central_requires_shared_cookie, SETUP, |db| {
    let h = host(db, Arc::new(Authority::default())).await?;
    let mut c = h.socket("board_token=old-board").await?;
    assert!(c.next().await?.is_none());
    h.close().await;
});
db_case!(joins_wait_for_authentication, SETUP, |db| {
    let a = Arc::new(Authority::default());
    a.blocked.store(true, Ordering::SeqCst);
    let h = host(db, a.clone()).await?;
    let mut c = h.socket("access_token=central").await?;
    tokio::time::timeout(Duration::from_secs(5), a.entered.notified()).await?;
    for (event, data, room) in [
        ("board:join", json!({"boardId":2}), "board:2"),
        ("project:join", json!({"projectId":3}), "project:3"),
    ] {
        c.send(event, data).await?;
        assert_eq!(
            c.expect("error").await?[1],
            json!({"message":"Не авторизован"})
        );
        assert!(member(&h, room).is_empty());
    }
    assert!(a.checked.lock().unwrap().is_empty());
    a.resume.notify_one();
    c.expect("activity:ready").await?;
    h.close().await;
});
db_case!(denied_board_join, SETUP, |db| {
    sqlx::query("UPDATE projects SET created_by_id=1 WHERE id=3")
        .execute(db)
        .await?;
    let h = host(db, Arc::new(legacy())).await?;
    let mut c = h.ready_user(7).await?;
    c.send("board:join", json!({"boardId":2})).await?;
    assert_eq!(
        c.expect("error").await?[1],
        json!({"message":"Доска не найдена"})
    );
    assert!(member(&h, "board:2").is_empty());
    h.close().await;
});
db_case!(acknowledge_after_join, SETUP, |db| {
    let h = host(db, Arc::new(legacy())).await?;
    let mut c = h.ready_user(7).await?;
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE boards IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    c.send("board:join", json!({"boardId":2})).await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), c.next())
            .await
            .is_err()
    );
    assert!(member(&h, "board:2").is_empty());
    tx.commit().await?;
    assert_eq!(c.expect("board:joined").await?[1], json!({"boardId":2}));
    assert_eq!(member(&h, "board:2"), [7]);
    h.close().await;
});
