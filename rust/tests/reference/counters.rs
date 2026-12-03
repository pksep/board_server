//! Original task-comment-counters.service fixtures at the public HTTP boundary.
use super::upstream::{Call, Reply};
use super::*;

const SETUP: &str = r#"
INSERT INTO users(id,initial,login,service_number,"createdAt","updatedAt") VALUES
(7,'Counter reader','Counter reader','counter-reader',now(),now()),(9,'Other','Other','other',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(1,'Project','CTR',7,now(),now());
INSERT INTO boards(id,title,project_id,"order","createdAt","updatedAt") VALUES(1,'Board',1,0,now(),now());
INSERT INTO board_columns(id,board_id,title,"order","createdAt","updatedAt") VALUES(1,1,'Column',0,now(),now());
INSERT INTO tasks(id,title,task_number,column_id,created_by_id,"order","createdAt","updatedAt")
VALUES(151,'Task',151,1,9,0,now(),now());
"#;

const COUNTERS: &str = "/api/comments/counters";
const MARK: &str = "/api/tasks/151/comments/read";

fn calls(t: &Case) -> Vec<Call> {
    t.upstream
        .calls()
        .into_iter()
        .filter(|c| c.path == COUNTERS)
        .collect()
}

fn reply(t: &Case, status: u16, data: Value) {
    t.upstream
        .respond(move |c| (c.path == COUNTERS).then(|| Reply::Json(status, data.clone())))
}

async fn request(t: &Case, method: Method, path: &str, status: u16) -> Result<Value> {
    let r = t
        .http
        .request(method, format!("{}{path}", t.server.address))
        .header("cookie", "access_token=isolated-session")
        .header("origin", "http://isolated.invalid")
        .send()
        .await?;
    let actual = r.status().as_u16();
    let value: Value = r.json().await?;
    ensure!(
        actual == status,
        "expected {status}, received {actual}: {value}"
    );
    Ok(value)
}

macro_rules! gateway_case {
    ($name:ident, |$t:ident| $body:block) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "requires isolated PostgreSQL, RabbitMQ and MinIO"]
        async fn $name() -> Result<()> {
            Case::run_with_auth(SETUP, false, async |$t: &Case| {
                $body;
                Ok(())
            })
            .await
        }
    };
}

gateway_case!(bounded_personal_batches, |t| {
    t.sql(r#"INSERT INTO tasks(id,title,task_number,column_id,created_by_id,"order","createdAt","updatedAt")
    SELECT n,'Task '||n,n,1,9,n,now(),now() FROM generate_series(1,1002) n WHERE n<>151;
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") SELECT id,7,now(),now() FROM tasks WHERE id<=1001;"#).await?;
    t.upstream.respond(|c| {
        (c.path == COUNTERS).then(|| {
            Reply::Json(
                200,
                json!(
                    c.body["entityIds"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|id| json!({"entityId":id,"total":2,"unread":1}))
                        .collect::<Vec<_>>()
                ),
            )
        })
    });
    let result = request(
        t,
        Method::GET,
        "/api/tasks/personal/comment-counters?scope=assigned",
        200,
    )
    .await?;
    let calls = calls(t);
    assert_eq!(calls.len(), 3);
    for call in calls {
        assert_eq!(call.body["markRead"], false);
        assert!(call.body.get("userId").is_none());
        assert!(call.body["entityIds"].as_array().unwrap().len() <= 500);
        assert_eq!(call.headers["cookie"], "access_token=isolated-session");
        assert_eq!(call.headers["origin"], "http://isolated.invalid");
        assert_eq!(call.headers["compress"], "no-compress");
    }
    assert_eq!(result["total"], 2002);
    assert_eq!(result["unread"], 1001);
    assert_eq!(result["taskIds"], json!((1..=1001).collect::<Vec<_>>()));
    assert_eq!(result["tasks"].as_array().unwrap().len(), 1001);
});

gateway_case!(mark_preserves_incoming_comments, |t| {
    reply(t, 200, json!([{"entityId":151,"total":5,"unread":1}]));
    let r = request(t, Method::POST, MARK, 201).await?;
    assert_eq!(r["total"], 5);
    assert_eq!(r["unread"], 1);
    assert_eq!(r["tasks"], json!([{"taskId":151,"total":5,"unread":1}]));
    let calls = calls(t);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].body,
        json!({"entityType":"tasks","entityIds":[151],"markRead":true})
    );
});

gateway_case!(check_access_before_mark, |t| {
    t.sql("UPDATE projects SET created_by_id=9").await?;
    request(t, Method::POST, MARK, 403).await?;
    assert!(calls(t).is_empty());
});

macro_rules! invalid_counter {
    ($name:ident, $rows:expr) => {
        gateway_case!($name, |t| {
            reply(t, 200, json!($rows));
            request(t, Method::POST, MARK, 503).await?;
            assert_eq!(calls(t).len(), 1);
        });
    };
}
invalid_counter!(missing_count, []);
invalid_counter!(unknown_entity,[{"entityId":999,"total":1,"unread":1}]);
invalid_counter!(unread_above_total,[{"entityId":151,"total":1,"unread":2}]);
invalid_counter!(negative_total,[{"entityId":151,"total":-1,"unread":0}]);
invalid_counter!(repeated_entity,[{"entityId":151,"total":1,"unread":0},{"entityId":151,"total":1,"unread":0}]);

gateway_case!(service_key_error_preserves_session, |t| {
    reply(t, 401, json!({}));
    request(t, Method::POST, MARK, 503).await?;
    t.request(None, Method::POST, "/tasks/151/comments/read", None, 401)
        .await?;
});
