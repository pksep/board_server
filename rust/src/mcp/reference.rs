use super::*;
use crate::{auth::Auth, reference_db::db_case};
use anyhow::Result;
use axum::{middleware, routing::get};
use sqlx::PgPool;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};
const SETUP: &str = r#"
INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") VALUES(7,'DA','DA','007',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(1,'Board','BRD',7,now(),now()),(8,'Новый продукт','NPR',7,now(),now());
INSERT INTO boards(id,title,project_id,"createdAt","updatedAt") VALUES(2,'Board',1,now(),now());
INSERT INTO board_columns(id,title,board_id,"createdAt","updatedAt") VALUES(3,'Three',2,now(),now()),(4,'Four',2,now(),now());
"#;
#[derive(Clone)]
struct Call {
    method: Method,
    path: String,
    params: std::collections::BTreeMap<String, String>,
    body: Value,
    headers: HeaderMap,
    user: Option<i32>,
}
#[derive(Clone, Default)]
struct Observed {
    calls: Arc<Mutex<Vec<Call>>>,
    permission: Arc<AtomicU8>,
}
impl Observed {
    fn at(&self, path: &str, method: Method) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.path == path && c.method == method)
            .cloned()
            .collect()
    }
    async fn request(&self, req: Request) -> Call {
        let (p, b) = req.into_parts();
        let b = to_bytes(b, 65536).await.unwrap();
        let url = reqwest::Url::parse(&format!("http://localhost{}", p.uri)).unwrap();
        let c = Call {
            method: p.method,
            path: url.path().into(),
            params: url
                .query_pairs()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            body: if b.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&b).unwrap()
            },
            headers: p.headers,
            user: p.extensions.get::<Session>().map(|s| s.id),
        };
        self.calls.lock().unwrap().push(c.clone());
        c
    }
}
async fn board(State(obs): State<Observed>, req: Request) -> Response {
    let c = obs.request(req).await;
    let result = match (c.method, c.path.as_str()) {
        (Method::GET, "/api/projects") => {
            json!([{"id":1,"title":"Board","prefix":"BRD","description":""}])
        }
        (Method::GET, "/api/projects/1") => {
            json!({"id":1,"title":"Board","taskAttributeDefinitions":[{"id":"flag","name":"Проверено","type":"boolean"},{"id":"count","name":"Количество","type":"number"},{"id":"text","name":"Описание","type":"text"}]})
        }
        (Method::GET, "/api/boards/2") => json!({"id":2,"projectId":1,"columns":[]}),
        (Method::GET, "/api/projects/1/boards") => json!([]),
        (Method::GET, "/api/tasks/3") => {
            json!({"id":3,"title":"Проверить","columnId":4,"customAttributeValues":{"flag":false,"count":0}})
        }
        (Method::GET, "/api/tasks/42") => json!({"id":42,"columnId":3,"title":"Task 42"}),
        (Method::PUT, "/api/tasks/3") => json!({"id":3}),
        (Method::POST, "/api/tasks/3/time-entries") => {
            json!({"id":9,"taskId":3,"userId":7,"durationMinutes":120,"comment":"Проверил чертежи"})
        }
        (Method::GET, "/api/tasks/3/time-entries") => json!({"items":[],"nextCursor":null}),
        (Method::GET, "/api/tasks/personal") => json!({"items":[],"offset":0,"hasMore":false}),
        (Method::GET, "/api/tasks/time-report") => {
            json!({"items":[{"id":24,"userId":8,"durationMinutes":120,"comment":"Проверил чертежи"}],"nextCursor":24})
        }
        (Method::POST, "/api/projects/1/boards") => {
            json!({"id":2,"projectId":1,"title":"Импорт Huly"})
        }
        (Method::POST, "/api/projects") => json!({"id":8,"title":"Новый продукт","prefix":"NPR"}),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(result).into_response()
}
async fn gateway(State(obs): State<Observed>, req: Request) -> Response {
    let c = obs.request(req).await;
    let data = match c.path.as_str() {
        "/api/authorization/me" => match obs.permission.load(Ordering::SeqCst) {
            0 => {
                json!({"permissions":[{"resource_code":"general.time-tracking","action":"view"},{"resource_code":"general.projects","action":"view"}]})
            }
            1 => json!({"permissions":[{"resource_code":"general.projects","action":"view"}]}),
            _ => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
        "/api/comments/by-entity/tasks/3" | "/api/comments/by-entity/tasks/42" => {
            json!({"rows":[],"count":0})
        }
        "/api/comments/create" => json!({"id":"comment-1","thread_id":"thread-1"}),
        "/api/auth/check" => match obs.permission.load(Ordering::SeqCst) {
            0 => {
                json!({"ok":true,"user":{"id":77,"login":"DA","tabel":"007"},"token":{"audience":"board-projects-mcp","scopes":["projects:read"],"clientId":"codex"}})
            }
            1 => json!({"ok":true,"user":{"id":77,"login":"DA","tabel":"007"}}),
            _ => json!({"ok":false}),
        },
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(data).into_response()
}
struct Probe {
    app: App,
    backend: Backend,
    actor: Actor,
    board: Observed,
    erp: Observed,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}
impl Drop for Probe {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Probe {
    async fn new(db: &PgPool) -> Result<Self> {
        let erp = Observed::default();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", tcp.local_addr()?);
        let upstream = Router::new().fallback(gateway).with_state(erp.clone());
        let server = tokio::spawn(async move { axum::serve(tcp, upstream).await });
        let auth = Auth::isolated(None, Some(url), "local-fixture");
        let app = App::isolated(db, auth.clone()).await?;
        let log = Observed::default();
        let report = Router::new()
            .route("/api/tasks/time-report", get(board))
            .route_layer(middleware::from_fn_with_state(
                auth,
                crate::permissions::authorize,
            ));
        let backend = Backend(
            Router::new()
                .merge(report)
                .fallback(board)
                .with_state(log.clone()),
        );
        Ok(Self {
            app,
            backend,
            actor: Actor {
                session: Session {
                    id: 7,
                    cookie: None,
                    access_token: Some("mcp-token".into()),
                },
                client: "jest".into(),
                scopes: SCOPES.into_iter().map(str::to_owned).collect(),
            },
            board: log,
            erp,
            server,
        })
    }
    async fn rpc(&self, method: &str, params: Value) -> Result<(StatusCode, HeaderMap, Value)> {
        let response = dispatch(
            &self.app,
            &self.backend,
            &self.actor,
            &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
        .await;
        let (p, b) = response.into_parts();
        let b = to_bytes(b, 2 * 1024 * 1024).await?;
        let wire = std::str::from_utf8(&b)?;
        let v: Value = if let Some(s) = wire.lines().find_map(|l| l.strip_prefix("data: ")) {
            serde_json::from_str(s)?
        } else {
            serde_json::from_str(wire)?
        };
        Ok((p.status, p.headers, v))
    }
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        let (s, _, v) = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await?;
        anyhow::ensure!(s == 200, "{name}: {s} {v}");
        Ok(v["result"].clone())
    }
}
db_case!(typed_tools_list_and_calls, SETUP, |db| {
    let p = Probe::new(db).await?;
    let (_, _, v) = p.rpc("tools/list", json!({})).await?;
    let mut actual = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    let mut expected="board_columns_list board_tasks_list boards_create boards_delete boards_get boards_reorder boards_update column_tasks_list columns_create columns_delete columns_get columns_reorder columns_update project_boards_list project_members_list project_members_update project_tags_list project_tags_create project_tags_delete project_tags_update projects_create projects_delete projects_favorite_set projects_get projects_list projects_reorder projects_update subtasks_create task_comments_create task_comments_list task_history_list tasks_personal_list task_attributes_get task_attributes_update task_time_entries_list task_time_entries_create task_time_report_get task_subtasks_list tasks_create tasks_delete tasks_by_number_list tasks_get tasks_move tasks_update users_list".split_whitespace().collect::<Vec<_>>();
    assert_eq!(scope("tasks_by_number_list"), "projects:read");
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);
    assert!(actual.iter().all(|n| SCOPES.contains(&scope(n))));
    assert_eq!(
        p.call("projects_list", json!({})).await?["structuredContent"],
        json!({"data":[{"id":1,"title":"Board","prefix":"BRD","description":""}]})
    );
    p.call("project_boards_list", json!({"projectId":1}))
        .await?;
    assert_eq!(
        p.board.at("/api/projects/1/boards", Method::GET)[0].user,
        Some(7)
    );
    p.call("boards_get", json!({"boardId":2})).await?;
    assert_eq!(p.board.at("/api/boards/2", Method::GET)[0].user, Some(7));
    p.call("task_comments_list", json!({"taskId":3})).await?;
    let call = &p.erp.at("/api/comments/by-entity/tasks/3", Method::GET)[0];
    assert_eq!(call.params["page"], "0");
    assert_eq!(call.params["limit"], "20");
    assert_eq!(call.headers["authorization"], "Bearer mcp-token");
});
db_case!(
    lookup_uses_visible_number_and_current_project_access,
    SETUP,
    |db| {
        sqlx::raw_sql(
        r#"
        INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt")
            VALUES(8,'other','other','008',now(),now());
        UPDATE projects SET created_by_id=8 WHERE id=8;
        INSERT INTO boards(id,title,project_id,"createdAt","updatedAt") VALUES(5,'Other',8,now(),now());
        INSERT INTO board_columns(id,title,board_id,"createdAt","updatedAt") VALUES(6,'Hidden',5,now(),now());
        INSERT INTO tasks(id,title,task_number,column_id,created_by_id,"createdAt","updatedAt") VALUES
            (1108,'Different card',12,3,7,now(),now()),(2993,'Exact card',1108,4,7,now(),now()),
            (2994,'Restricted card',1108,6,8,now(),now());
        "#,
    )
    .execute(db)
    .await?;
        let p = Probe::new(db).await?;
        let lookup = |number: &str| p.call("tasks_by_number_list", json!({"number":number}));
        let visible = lookup("brd-1108").await?["structuredContent"]["data"].clone();
        assert_eq!(visible["items"][0]["id"], 2993);
        assert_eq!(visible["items"][0]["columnTitle"], "Four");
        assert_eq!(visible["items"][0]["createdByMe"], true);
        assert_eq!(visible["hasMore"], false);
        assert_eq!(lookup("1108").await?["structuredContent"]["data"], visible);
        assert_eq!(
            lookup("NPR-1108").await?["structuredContent"]["data"],
            json!({"items":[],"hasMore":false})
        );
        for valid in ["1", "999999999", "BRD-2000000000", "2147483647"] {
            assert_eq!(
                lookup(valid).await?["structuredContent"]["data"],
                json!({"items":[],"hasMore":false})
            );
        }
        for invalid in [
            "",
            "0",
            "-1",
            "BRD-0",
            "BRD-01",
            "2147483648",
            "9999999999",
            "BRD-2147483648",
            "invalid-input",
            "BRD-1%",
        ] {
            assert_eq!(lookup(invalid).await?["isError"], true);
        }

        sqlx::query(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(8,7,now(),now())"#)
        .execute(db)
        .await?;
        let authorized = lookup("1108").await?["structuredContent"]["data"].clone();
        assert_eq!(authorized["items"].as_array().unwrap().len(), 2);
        assert_eq!(authorized["items"][1]["createdByMe"], false);
        sqlx::query(r#"UPDATE tasks SET "deletedAt"=now() WHERE id=2994"#)
            .execute(db)
            .await?;
        assert_eq!(lookup("1108").await?["structuredContent"]["data"], visible);
        sqlx::query(r#"UPDATE boards SET "deletedAt"=now() WHERE id=2"#)
            .execute(db)
            .await?;
        assert_eq!(
            lookup("BRD-1108").await?["structuredContent"]["data"]["items"],
            json!([])
        );
    }
);

db_case!(
    lookup_limits_bare_numbers_without_hiding_ambiguity,
    SETUP,
    |db| {
        sqlx::raw_sql(
            r#"
        INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt")
            SELECT n,'Project','QA'||chr(n-35),7,now(),now() FROM generate_series(100,120)n;
        INSERT INTO boards(id,title,project_id,"createdAt","updatedAt")
            SELECT n,'Board',n,now(),now() FROM generate_series(100,120)n;
        INSERT INTO board_columns(id,title,board_id,"createdAt","updatedAt")
            SELECT n,'Column',n,now(),now() FROM generate_series(100,120)n;
        INSERT INTO tasks(id,title,task_number,column_id,created_by_id,"createdAt","updatedAt")
            SELECT n,'Task',42,n,7,now(),now() FROM generate_series(100,120)n;
        "#,
        )
        .execute(db)
        .await?;
        let p = Probe::new(db).await?;
        let many = p
            .call("tasks_by_number_list", json!({"number":"42"}))
            .await?;
        let page = &many["structuredContent"]["data"];
        assert_eq!(page["items"].as_array().unwrap().len(), 20);
        assert_eq!(page["hasMore"], true);
        let exact = p
            .call("tasks_by_number_list", json!({"number":"QAU-42"}))
            .await?;
        assert_eq!(exact["structuredContent"]["data"]["items"][0]["id"], 120);
    }
);

db_case!(task_attributes_and_current_user_time, SETUP, |db| {
    let p = Probe::new(db).await?;
    let r = p.call("task_attributes_get", json!({"taskId":3})).await?;
    let attrs = r["structuredContent"]["data"]["attributes"]
        .as_array()
        .unwrap();
    assert_eq!(attrs.len(), 3);
    for (r, (id, val, has)) in attrs.iter().zip([
        ("flag", json!(false), true),
        ("count", json!(0), true),
        ("text", Value::Null, false),
    ]) {
        assert_eq!(r["id"], id);
        assert_eq!(r["value"], val);
        assert_eq!(r["hasValue"], has);
    }
    let input = json!({"taskId":3,"taskTitle":"Проверить","attributes":[{"id":"flag","name":"Проверено","type":"boolean","value":false}],"idempotencyKey":"task-attrs-1"});
    assert_ne!(
        p.call("task_attributes_update", input).await?["isError"],
        true
    );
    let write = &p.board.at("/api/tasks/3", Method::PUT)[0];
    assert_eq!(write.body, json!({"customAttributeChanges":{"flag":false}}));
    assert_eq!(write.user, Some(7));
    assert_eq!(p.call("task_attributes_update",json!({"taskId":3,"taskTitle":"Проверить","attributes":[{"id":"missing","name":"Нет поля","type":"text","value":"test"}],"idempotencyKey":"task-attrs-2"})).await?["isError"],true);
    assert_eq!(p.board.at("/api/tasks/3", Method::PUT).len(), 1);
    let input = json!({"taskId":3,"taskTitle":"Проверить","durationMinutes":120,"comment":"Проверил чертежи","idempotencyKey":"task-time-1"});
    assert_ne!(
        p.call("task_time_entries_create", input).await?["isError"],
        true
    );
    let write = &p.board.at("/api/tasks/3/time-entries", Method::POST)[0];
    assert_eq!(write.user, Some(7));
    assert_eq!(
        write.body,
        json!({"durationMinutes":120,"comment":"Проверил чертежи"})
    );
    assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM mcp_project_operations WHERE tool_name='task_time_entries_create' AND idempotency_key='task-time-1' AND actor_user_id=7 AND status='completed')").fetch_one(db).await?);
    for d in [json!(0), json!(-1), json!(1.5), json!(525601)] {
        assert_eq!(p.call("task_time_entries_create",json!({"taskId":3,"taskTitle":"Проверить","durationMinutes":d,"idempotencyKey":"invalid-time"})).await?["isError"],true);
    }
    assert_eq!(
        p.board.at("/api/tasks/3/time-entries", Method::POST).len(),
        1
    );
    p.call(
        "task_time_entries_list",
        json!({"taskId":3,"limit":10,"beforeId":9}),
    )
    .await?;
    let read = &p.board.at("/api/tasks/3/time-entries", Method::GET)[0];
    assert_eq!(read.user, Some(7));
    assert_eq!(read.params["limit"], "10");
    assert_eq!(read.params["beforeId"], "9");
    p.call(
        "tasks_personal_list",
        json!({"scope":"assigned","offset":20}),
    )
    .await?;
    let read = &p.board.at("/api/tasks/personal", Method::GET)[0];
    assert_eq!(read.user, Some(7));
    assert_eq!(read.params["scope"], "assigned");
    assert_eq!(read.params["offset"], "20");
    assert_eq!(read.params["limit"], "20");
});
db_case!(time_report_permission_before_data, SETUP, |db| {
    let mut p = Probe::new(db).await?;
    let args = json!({"start":"2026-10-26T00:00:00+03:00","end":"2026-10-27T00:00:00+03:00","limit":1,"beforeId":30});
    let r = p.call("task_time_report_get", args.clone()).await?;
    assert_eq!(
        r["structuredContent"],
        json!({"data":{"items":[{"id":24,"userId":8,"durationMinutes":120,"comment":"Проверил чертежи"}],"nextCursor":24,"currentUserId":7}})
    );
    let read = &p.board.at("/api/tasks/time-report", Method::GET)[0];
    assert_eq!(read.user, Some(7));
    for (k, v) in args.as_object().unwrap() {
        assert_eq!(
            read.params[k],
            v.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string())
        );
    }
    let auth = &p.erp.at("/api/authorization/me", Method::GET)[0];
    assert_eq!(auth.headers["authorization"], "Bearer mcp-token");
    assert_eq!(auth.headers["compress"], "no-compress");
    for state in [1, 2] {
        p.erp.permission.store(state, Ordering::SeqCst);
        assert_eq!(
            p.call("task_time_report_get", args.clone()).await?["isError"],
            true
        );
        assert_eq!(p.board.at("/api/tasks/time-report", Method::GET).len(), 1);
    }
    for (k, v) in [
        ("start", json!("invalid")),
        ("end", json!("2026-10-27")),
        ("limit", json!(501)),
        ("beforeId", json!(0)),
    ] {
        let mut invalid = args.clone();
        invalid[k] = v;
        assert_eq!(
            p.call("task_time_report_get", invalid).await?["isError"],
            true
        );
    }
    assert_eq!(p.board.at("/api/tasks/time-report", Method::GET).len(), 1);
    p.actor.scopes.clear();
    let n = p.erp.at("/api/authorization/me", Method::GET).len();
    assert_eq!(
        p.rpc(
            "tools/call",
            json!({"name":"task_time_report_get","arguments":args})
        )
        .await?
        .0,
        403
    );
    assert_eq!(p.erp.at("/api/authorization/me", Method::GET).len(), n);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_project_operations")
            .fetch_one(db)
            .await?,
        0
    );
});
db_case!(idempotent_board_creation, SETUP, |db| {
    let p = Probe::new(db).await?;
    let r=p.call("boards_create",json!({"projectId":1,"projectTitle":"Board","title":"Импорт Huly","idempotencyKey":"board-create-1"})).await?;
    assert_eq!(
        r["structuredContent"],
        json!({"data":{"id":2,"projectId":1,"title":"Импорт Huly"}})
    );
    let write = &p.board.at("/api/projects/1/boards", Method::POST)[0];
    assert_eq!(write.user, Some(7));
    assert_eq!(write.body, json!({"title":"Импорт Huly"}));
    assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM mcp_project_operations WHERE actor_user_id=7 AND project_id=1 AND tool_name='boards_create' AND idempotency_key='board-create-1' AND status='completed')").fetch_one(db).await?);
});
db_case!(validate_board_dates_before_write, SETUP, |db| {
    let p = Probe::new(db).await?;
    assert_eq!(p.call("boards_create",json!({"projectId":1,"projectTitle":"Board","title":"Некорректный период","startDate":"завтра","idempotencyKey":"board-invalid-date-1"})).await?["isError"],true);
    assert!(
        p.board
            .at("/api/projects/1/boards", Method::POST)
            .is_empty()
    );
});
db_case!(confirmed_project_creation, SETUP, |db| {
    let p = Probe::new(db).await?;
    let r = p
        .call(
            "projects_create",
            json!({"title":"Новый продукт","prefix":"NPR","idempotencyKey":"project-create-8"}),
        )
        .await?;
    assert_eq!(
        r["structuredContent"],
        json!({"data":{"id":8,"title":"Новый продукт","prefix":"NPR"}})
    );
    let write = &p.board.at("/api/projects", Method::POST)[0];
    assert_eq!(write.user, Some(7));
    assert_eq!(write.body, json!({"title":"Новый продукт","prefix":"NPR"}));
});
db_case!(list_comments_with_delegated_session, SETUP, |db| {
    let mut p = Probe::new(db).await?;
    p.actor.client = "codex".into();
    p.actor.session.access_token = Some("short-lived-mcp-token".into());
    let r = p
        .call(
            "task_comments_list",
            json!({"taskId":42,"page":0,"limit":20}),
        )
        .await?;
    assert_eq!(r["structuredContent"]["data"], json!({"rows":[],"count":0}));
    assert_eq!(p.board.at("/api/tasks/42", Method::GET)[0].user, Some(7));
    let call = &p.erp.at("/api/comments/by-entity/tasks/42", Method::GET)[0];
    assert_eq!(call.params["page"], "0");
    assert_eq!(call.params["limit"], "20");
    assert_eq!(
        call.headers["authorization"],
        "Bearer short-lived-mcp-token"
    );
});
db_case!(create_reply_excludes_token, SETUP, |db| {
    let mut p = Probe::new(db).await?;
    p.actor.client = "codex".into();
    p.actor.session.access_token = Some("short-lived-mcp-token".into());
    let r=p.call("task_comments_create",json!({"taskId":42,"taskTitle":"Task 42","content":"<p>Готово</p>","threadId":"thread-1","answerCommentId":"comment-0","idempotencyKey":"comment-key-1"})).await?;
    assert_eq!(
        r["structuredContent"]["data"],
        json!({"id":"comment-1","thread_id":"thread-1"})
    );
    let call = &p.erp.at("/api/comments/create", Method::POST)[0];
    assert_eq!(
        call.body,
        json!({"content":"<p>Готово</p>","entityId":42,"entityType":"tasks","threadId":"thread-1","answerCommentId":"comment-0"})
    );
    assert!(!call.body.to_string().contains("short-lived-mcp-token"));
});

mod auth_guard;
