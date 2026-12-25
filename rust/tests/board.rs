#[path = "support/collaboration.rs"]
mod collaboration;
#[path = "support/commands.rs"]
mod commands;
#[path = "support/deployment.rs"]
mod deployment;
#[path = "support/files.rs"]
mod files;
#[path = "support/mcp.rs"]
mod mcp;
#[path = "support/realtime.rs"]
mod realtime;
mod reference;
mod support;
#[path = "support/task_changes.rs"]
mod task_changes;
use anyhow::{Result, ensure};
use axum::{Json, Router, routing::post};
use jsonwebtoken::{EncodingKey, Header};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use support::{SECRET, TestDb};

// Keep fresh installs and concurrent upgrades on the same schema revision.
const EXPECTED_MIGRATIONS: usize = 30;

fn jwt(id: i32) -> Result<String> {
    Ok(jsonwebtoken::encode(
        &Header::default(),
        &json!({"id":id,"exp":chrono::Utc::now().timestamp()+600}),
        &EncodingKey::from_secret(SECRET.as_bytes()),
    )?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires isolated PostgreSQL, RabbitMQ and MinIO"]
async fn board_navigation_permissions_and_migrations() -> Result<()> {
    let fixture = TestDb::new().await?;
    let result = exercise(&fixture).await;
    fixture.finish().await?;
    result
}

async fn exercise(f: &TestDb) -> Result<()> {
    ensure!(
        f.migrate("status")?
            .lines()
            .filter(|s| s.starts_with("pending "))
            .count()
            == EXPECTED_MIGRATIONS
    );
    ensure!(f.migrate("up")?.lines().count() == EXPECTED_MIGRATIONS);
    ensure!(f.migrate("up")?.is_empty());
    // An older installation may already have these columns from model synchronization.
    sqlx::query(
        r#"DELETE FROM "SequelizeMeta" WHERE name='20261201180000-add-task-notification-kind.js'"#,
    )
    .execute(&f.db)
    .await?;
    ensure!(f.migrate("up")?.lines().count() == 1);
    let index = || {
        sqlx::query_scalar::<_, bool>(
            "SELECT to_regclass('public.tasks_active_number_idx') IS NOT NULL",
        )
        .fetch_one(&f.db)
    };
    ensure!(index().await?);
    f.migrate("down")?;
    ensure!(!index().await?);
    ensure!(f.migrate("up")?.lines().count() == 1);
    ensure!(index().await?);

    let revoked = Arc::new(AtomicBool::new(false));
    let state = revoked.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let authority = format!("http://{}", listener.local_addr()?);
    let service=Router::new().route("/auth/introspect",post(move|Json(body):Json<Value>|{
        let state=state.clone();
        async move{
            let blocked=state.load(Ordering::SeqCst);
            let valid=body["audience"]=="board" && body["token"].as_str().is_some_and(|s|s.ends_with(".valid"));
            Json(json!({"active":valid && !blocked,"user":{"id":42,"login":"tester","tabel":"T42","role":{"name":"master"}}}))
        }
    })).route("/api/comments/counters",post(|headers:axum::http::HeaderMap,Json(body):Json<Value>|async move{
        assert_eq!(headers["X-Comments-Counters-Key"],"private-local-test-key-for-comment-counters");
        assert!(headers.contains_key("authorization") || headers.contains_key("cookie"));
        Json(body["entityIds"].as_array().unwrap().iter().map(|id|json!({"entityId":id,"total":3,"unread":if body["markRead"]==true{0}else{1}})).collect::<Vec<_>>())
    })).route("/api/auth/check",post(|Json(body):Json<Value>|async move{
        if matches!(body["token"].as_str(),Some("qa-mcp-read"|"qa-mcp-write")){
            let scopes=if body["token"]=="qa-mcp-read"{json!(["projects:read"])}else{json!(["projects:read","projects:create","projects:update","projects:delete","projects:members"])};
            return Json(json!({"ok":true,"user":{"id":42,"login":"tester","tabel":"T42"},"token":{"audience":"board-projects-mcp","scopes":scopes,"clientId":"qa"}}));
        }
        Json(json!({"ok":body["token"]=="legacy.test.valid","user":{"id":43,"login":"legacy","tabel":"T43"}}))
    })).route("/api/comments/create",post(|Json(v):Json<Value>|async move{Json(v)}))
    .route("/api/comments/by-entity/tasks/{id}",axum::routing::get(||async{Json(json!([]))})).route("/api/authorization/me",axum::routing::get(|headers:axum::http::HeaderMap|async move{
        let token=headers.get("cookie").and_then(|v|v.to_str().ok()).unwrap_or("");
        let mut grants=vec![json!({"resource_code":"general.time-tracking","action":"view"})];
        if token.starts_with("access_token=ey") || headers.get("authorization").is_some_and(|s|s=="Bearer qa-mcp-write") {
            grants.push(json!({"resource_code":"general.time-tracking","action":"create"}));
            grants.push(json!({"resource_code":"general.projects","action":"view"}));
            grants.push(json!({"resource_code":"production.tasks","action":"view"}));
        }
        Json(json!({"permissions":grants}))
    }));
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let planning_listener = f.listener("board.production-planning.changed").await?;
    let server = f.start(&f.url, Some(&authority), Some(&authority))?;
    let http = Client::builder().no_proxy().build()?;
    use base64::Engine;
    let central = format!(
        "{}.claims.valid",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","kid":"qa"}"#)
    );
    let req = |method: Method, path: &str| {
        http.request(method, format!("{}{path}", server.address))
            .header("Origin", "https://board.test")
    };
    let get = |path: &str| req(Method::GET, path).bearer_auth(&central);
    let json_get = |path: &str| get(path).send();
    assert_eq!(
        req(Method::GET, "/api/projects").send().await?.status(),
        401
    );
    assert_eq!(
        http.get(format!("{}/api/projects", server.address))
            .send()
            .await?
            .status(),
        403
    );
    assert_eq!(
        req(Method::POST, "/api/auth/check")
            .json(&json!({"token":central}))
            .send()
            .await?
            .status(),
        201
    );
    assert_eq!(
        req(Method::GET, "/api/projects")
            .header(
                "cookie",
                format!("access_token={central}; access_token=legacy.test.valid")
            )
            .send()
            .await?
            .status(),
        401
    );
    let cookie = req(Method::GET, "/api/projects")
        .header(
            "cookie",
            format!("access_token={central}; board_token=stale"),
        )
        .send()
        .await?;
    assert!(
        cookie.headers()["set-cookie"]
            .to_str()?
            .contains("Max-Age=0")
    );
    let user: i32 = sqlx::query_scalar("SELECT id FROM users WHERE erp_id='42'")
        .fetch_one(&f.db)
        .await?;
    assert_eq!(user, 1);
    sqlx::raw_sql(include_str!("navigation.sql"))
        .execute(&f.db)
        .await?;
    let projects = json_get("/api/projects")
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(projects.as_array().unwrap().len(), 2);
    assert_eq!(projects[0]["id"], 11);
    assert_eq!(get("/api/projects/13").send().await?.status(), 404);
    assert_eq!(get("/api/projects/13/boards").send().await?.status(), 404);
    let page = get("/api/projects/11/boards?limit=1&includeColumnTitles=true")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(page["items"][0]["columns"][0]["title"], "Work");
    assert_eq!(page["items"][0]["tasksCount"], 1);
    let result = get("/api/boards/20/columns")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(result[0]["order"], 0);
    let result = get("/api/boards/20/tasks")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(result[0]["subtasks"][0]["id"], 51);
    let task = get("/api/tasks/50")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(task["assignees"][0]["userId"], 1);
    assert_eq!(task["assignees"][1]["userId"], 2);
    assert_eq!(task["column"]["boardId"], 20);
    assert_eq!(task["commentsCount"], 3);
    assert_eq!(task["subtasks"][0]["commentsCount"], 3);
    for (path, expected, attr) in [
        (
            "/api/projects/11/gantt?assigneeIds=2&summaryOnly=true",
            json!(1),
            "total",
        ),
        (
            "/api/tasks/personal?scope=assigned&includeColumnOptions=true",
            json!(1),
            "total",
        ),
        ("/api/tasks/by-executor?erpUserId=42", json!(1), "total"),
        (
            "/api/tasks/personal/comment-counters?scope=assigned",
            json!(3),
            "total",
        ),
        (
            "/api/columns/30/tasks?limit=2&search=Subtask",
            json!(1),
            "total",
        ),
        (
            "/api/columns/30/tasks?limit=1&includeSubtasks=true&flatSubtasks=true",
            json!(2),
            "total",
        ),
    ] {
        let r = get(path)
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(r[attr], expected, "{path} {r}");
    }
    assert_eq!(
        req(Method::POST, "/api/tasks/50/comments/read")
            .bearer_auth(&central)
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["unread"],
        0
    );
    assert_eq!(
        get("/api/tasks/executor-workload?start=2026-01-01&end=2026-01-15")
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?,
        json!([])
    );
    let subs = get("/api/tasks/50/subtasks")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(subs[0]["parentTaskId"], 50);
    for (path, expected) in [
        (
            "/api/tasks/50/history",
            json!({"items":[],"nextCursor":null}),
        ),
        (
            "/api/tasks/50/time-entries",
            json!({"items":[],"nextCursor":null,"totalMinutes":0}),
        ),
        ("/api/projects/check-prefix/aaa", json!({"available":false})),
    ] {
        assert_eq!(
            get(path)
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await?,
            expected
        );
    }
    let api = |method, path| req(method, path).bearer_auth(&central);
    for expected in [true, false] {
        let response = api(Method::PATCH, "/api/projects/11/favorite")
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(response["isFavorite"], expected);
    }
    assert_eq!(
        api(Method::PATCH, "/api/projects/reorder")
            .json(&json!({"ids":[10,11]}))
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(
        api(Method::PATCH, "/api/projects/reorder")
            .json(&json!({"ids":[11,11]}))
            .send()
            .await?
            .status(),
        400
    );
    assert_eq!(
        api(Method::DELETE, "/api/projects/11")
            .send()
            .await?
            .status(),
        403
    );
    let tag = api(Method::POST, "/api/projects/11/tags")
        .json(&json!({"label":"Test","color":"red"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let id = tag["id"].as_i64().unwrap();
    let path = format!("/api/tags/{id}");
    let edited = api(Method::PUT, &path)
        .json(&json!({"label":"Edited"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(edited["color"], "red");
    assert_eq!(edited["label"], "Edited");
    sqlx::query(r#"INSERT INTO task_tags(task_id,project_tag_id,"createdAt","updatedAt") VALUES(50,$1,now(),now())"#).bind(id as i32).execute(&f.db).await?;
    assert_eq!(api(Method::DELETE, &path).send().await?.status(), 200);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM task_tags")
        .fetch_one(&f.db)
        .await?;
    assert_eq!(count, 0);
    let tags = get("/api/projects/11/tags")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(tags, json!([]));
    let tracked = api(Method::POST, "/api/tasks/50/time-entries")
        .json(&json!({"userId":2,"durationMinutes":15,"comment":" note "}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(tracked["createdById"], 1);
    assert_eq!(tracked["userId"], 2);
    assert_eq!(tracked["comment"], "note");
    let billed = api(Method::POST, "/api/time-entries")
        .json(&json!({"durationMinutes":7}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert!(billed["taskId"].is_null());
    let start = chrono::Utc::now().date_naive() - chrono::Duration::days(1);
    let end = start + chrono::Duration::days(2);
    for (path, minutes) in [("time-entries", 7), ("tasks/time-report", 15)] {
        let url = format!("/api/{path}?start={start}&end={end}");
        let report = get(&url)
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(report["items"].as_array().unwrap().len(), 1);
        assert_eq!(report["items"][0]["durationMinutes"], minutes);
    }
    assert_eq!(
        req(Method::POST, "/api/time-entries")
            .bearer_auth("legacy.test.valid")
            .json(&json!({"durationMinutes":7}))
            .send()
            .await?
            .status(),
        403
    );
    check_planning(f, &http, &server.address, &central, &planning_listener).await?;
    realtime::check(&http, &server.address, &central).await?;
    collaboration::exercise(f, &http, &server.address, &central).await?;
    task_changes::check(f, &http, &server.address, &central).await?;
    files::check(&http, &server.address, &central).await?;
    mcp::check(f, &http, &server.address).await?;
    commands::check(f).await?;
    revoked.store(true, Ordering::SeqCst);
    assert_eq!(get("/api/boards/20").send().await?.status(), 401);
    drop(server);
    let legacy = f.start(&f.url, None, Some(&authority))?;
    let url = format!("{}/api/projects", legacy.address);
    let req = |path: &str| http.get(path).header("origin", "https://board.test");
    let initial = req(&url)
        .header("cookie", "access_token=legacy.test.valid")
        .send()
        .await?
        .error_for_status()?;
    let board = initial.headers()["set-cookie"]
        .to_str()?
        .split(';')
        .next()
        .unwrap();
    assert_eq!(
        req(&url)
            .header("cookie", format!("{board}; access_token=legacy.test.valid"))
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(
        req(&url).header("cookie", board).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        req(&url)
            .header("cookie", format!("{board}; access_token=revoked"))
            .send()
            .await?
            .status(),
        401
    );
    let response = http
        .post(format!("{}/api/auth/check", legacy.address))
        .header("origin", "https://board.test")
        .json(&json!({"token":jwt(42)?}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(response["user"]["id"], 42);
    Ok(())
}

async fn check_planning(
    f: &TestDb,
    http: &Client,
    base: &str,
    token: &str,
    listener: &lapin::Queue,
) -> Result<()> {
    use lapin::{BasicProperties, options::*};
    use std::time::Duration;
    use tokio::time::{sleep, timeout};
    let ch = &f.channel;
    let changed = "board.production-planning.changed";
    assert!(
        ch.basic_get(listener.name().clone(), BasicGetOptions { no_ack: true })
            .await?
            .is_none()
    );
    let deleted = http
        .delete(format!("{base}/api/projects/10"))
        .header("origin", "https://board.test")
        .bearer_auth(token)
        .send()
        .await?;
    assert_eq!(deleted.status(), 200);
    let recv = || async {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(m) = ch
                    .basic_get(listener.name().clone(), BasicGetOptions { no_ack: true })
                    .await?
                {
                    return Ok::<Value, anyhow::Error>(serde_json::from_slice(&m.delivery.data)?);
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    };
    assert_eq!(recv().await?, json!({"pattern":changed,"data":{}}));
    sqlx::raw_sql("UPDATE board_columns SET status='in_progress';UPDATE tasks SET time_norm_minutes=25;UPDATE users SET erp_id='123' WHERE id=2;").execute(&f.db).await?;
    let reply_to = listener.name();
    let read = |body: Value| async move {
        ch.basic_publish(
            "erp".into(),
            "board.production-planning.read".into(),
            BasicPublishOptions::default(),
            &serde_json::to_vec(&body)?,
            BasicProperties::default().with_reply_to(reply_to.clone()),
        )
        .await?
        .await?;
        recv().await
    };
    let work = read(json!({"resourceId":123,"actorErpId":42,"taskIds":[50]})).await?;
    assert_eq!(work["items"][0]["taskId"], 50, "{work}");
    assert_eq!(work["items"][0]["timeNormMinutes"], 25);
    assert_eq!(
        read(json!({"resourceId":123,"actorErpId":333,"taskIds":[50]})).await?["status"],
        403
    );
    assert_eq!(
        read(json!({"resourceId":123,"actorErpId":42,"taskIds":[]})).await?["status"],
        400
    );
    let project = |version: &str, tasks: Value| {
        let body =
            serde_json::to_vec(&json!({"resourceId":123,"version":version,"tasks":tasks})).unwrap();
        async move {
            ch.basic_publish(
                "erp".into(),
                "board.production-planning.dates".into(),
                BasicPublishOptions::default(),
                &body,
                BasicProperties::default(),
            )
            .await?
            .await?;
            Ok::<_, anyhow::Error>(())
        }
    };
    let applied = |version: i64| async move {
        timeout(Duration::from_secs(3), async {
            loop {
                let v: Option<i64> = sqlx::query_scalar(
                    "SELECT version FROM production_queue_versions WHERE resource_id=123",
                )
                .fetch_optional(&f.db)
                .await?;
                if v == Some(version) {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    };
    project(
        "2",
        json!([{"taskId":50,"startTime":"2026-12-02T08:00:00Z"}]),
    )
    .await?;
    applied(2).await?;
    let assigned = || {
        sqlx::query_scalar::<_,bool>("SELECT production_start_date IS NOT NULL FROM task_assignees WHERE task_id=50 AND user_id=2").fetch_one(&f.db)
    };
    assert!(assigned().await?);
    project("1", json!([])).await?;
    project("3", json!([{"taskId":50,"startTime":"invalid"}])).await?;
    project("4", json!([])).await?;
    applied(4).await?;
    assert!(!assigned().await?);
    Ok(())
}
