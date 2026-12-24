use super::TestDb;
use anyhow::{Context, Result, ensure};
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::HashSet;
struct Peer<'a> {
    client: &'a Client,
    base: &'a str,
}
impl Peer<'_> {
    async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let response = self
            .client
            .post(format!("{}/mcp/projects", self.base))
            .bearer_auth("qa-mcp-write")
            .header("accept", "text/event-stream, application/json")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let body: Value = serde_json::from_str(
            response
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .context("MCP response")?,
        )?;
        ensure!(body.get("error").is_none(), "{method}: {body}");
        Ok(body["result"].clone())
    }
    async fn call(&self, name: &str, mut args: Value) -> Result<Value> {
        if !name.ends_with("_get") && !name.ends_with("_list") {
            args["idempotencyKey"] = json!(format!("native-qa-{name}"));
        }
        let r = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await?;
        ensure!(r["isError"] != true, "{name}: {r}");
        Ok(r["structuredContent"]["data"].clone())
    }
}
pub async fn check(f: &TestDb, http: &Client, base: &str) -> Result<()> {
    let peer = Peer { client: http, base };
    ensure!(
        http.get(format!(
            "{base}/.well-known/oauth-protected-resource/mcp/projects"
        ))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?["scopes_supported"]
            .as_array()
            .unwrap()
            .len()
            == 5
    );
    ensure!(
        http.post(format!("{base}/mcp/projects"))
            .send()
            .await?
            .status()
            == 401
    );
    ensure!(http.post(format!("{base}/mcp/projects")).bearer_auth("qa-mcp-read").header("accept","application/json, text/event-stream").json(&json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{"name":"tasks_delete","arguments":{}}})).send().await?.status()==403);
    ensure!(
        peer.rpc("initialize", json!({"protocolVersion":"2025-06-18"}))
            .await?["protocolVersion"]
            == "2025-06-18"
    );
    let tools = peer.rpc("tools/list", json!({})).await?;
    let mut remaining: HashSet<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(remaining.len(), 45);
    macro_rules! call {
        ($n:expr,$a:expr) => {{
            remaining.remove($n);
            peer.call($n, $a).await?
        }};
    }
    let p = call!("projects_create", json!({"title":"MCP","prefix":"MCP"}))["id"].clone();
    ensure!(
        peer.call("projects_create", json!({"title":"MCP","prefix":"MCP"}))
            .await?["id"]
            == p
    );
    let r = peer
        .rpc("resources/read", json!({"uri":format!("project://{p}")}))
        .await?;
    ensure!(r["contents"][0]["text"].as_str().unwrap().contains("MCP"));
    call!(
        "projects_update",
        json!({"projectId":p,"projectTitle":"MCP","description":"changed"})
    );
    call!(
        "project_members_update",
        json!({"projectId":p,"projectTitle":"MCP","membersIds":[2],"memberNames":["Owner"]})
    );
    call!(
        "projects_favorite_set",
        json!({"projectId":p,"projectTitle":"MCP","isFavorite":true})
    );
    let ps = call!("projects_list", json!({}));
    let ps = ps.as_array().unwrap();
    call!(
        "projects_reorder",
        json!({"projectIds":ps.iter().map(|v|&v["id"]).collect::<Vec<_>>(),"projectTitles":ps.iter().map(|v|&v["title"]).collect::<Vec<_>>()})
    );
    let b = call!(
        "boards_create",
        json!({"projectId":p,"projectTitle":"MCP","title":"B"})
    )["id"]
        .clone();
    call!(
        "boards_update",
        json!({"boardId":b,"boardTitle":"B","title":"Board"})
    );
    call!(
        "boards_reorder",
        json!({"projectId":p,"projectTitle":"MCP","boardIds":[b],"boardTitles":["Board"]})
    );
    let c = call!(
        "columns_create",
        json!({"boardId":b,"boardTitle":"Board","title":"C"})
    )["id"]
        .clone();
    call!(
        "columns_update",
        json!({"columnId":c,"columnTitle":"C","title":"Column"})
    );
    call!(
        "columns_reorder",
        json!({"boardId":b,"boardTitle":"Board","columnIds":[c],"columnTitles":["Column"]})
    );
    let tag = call!(
        "project_tags_create",
        json!({"projectId":p,"projectTitle":"MCP","label":"Tag","color":"#ffffff"})
    )["id"]
        .clone();
    call!(
        "project_tags_update",
        json!({"projectId":p,"projectTitle":"MCP","tagId":tag,"tagLabel":"Tag","label":"New"})
    );
    let t=call!("tasks_create",json!({"columnId":c,"columnTitle":"Column","title":"Task","assigneeIds":[2],"assigneeNames":["Owner"],"tagIds":[tag],"tagLabels":["New"]}))["id"].clone();
    call!(
        "tasks_update",
        json!({"taskId":t,"taskTitle":"Task","priority":"high"})
    );
    call!(
        "tasks_move",
        json!({"taskId":t,"taskTitle":"Task","columnId":c,"columnTitle":"Column","order":0})
    );
    call!(
        "subtasks_create",
        json!({"parentTaskId":t,"parentTaskTitle":"Task","title":"Nested"})
    );
    let lookup = call!("tasks_by_number_list", json!({"number":"mcp-1"}));
    let rows = lookup["items"].as_array().context("task lookup")?;
    ensure!(rows.len() == 1 && lookup["hasMore"] == false);
    ensure!(rows[0]["id"] == t && rows[0]["taskCode"] == "MCP-1");
    ensure!(rows[0]["boardId"] == b && rows[0]["columnId"] == c);
    ensure!(rows[0]["projectId"] == p && rows[0]["createdByMe"] == true);
    let nested = call!("tasks_by_number_list", json!({"number":"MCP-2"}));
    ensure!(nested["items"][0]["parentTaskId"] == t);
    let missing = call!("tasks_by_number_list", json!({"number":"MCP-2147483647"}));
    ensure!(missing == json!({"items":[],"hasMore":false}));
    let numeric = call!("tasks_by_number_list", json!({"number":"1"}));
    ensure!(
        numeric["items"]
            .as_array()
            .context("numeric task lookup")?
            .iter()
            .any(|item| item["id"] == t)
    );
    sqlx::query("UPDATE projects SET task_attribute_definitions=$2 WHERE id=$1")
        .bind(p.as_i64().unwrap() as i32)
        .bind(json!([{"id":"flag","type":"boolean","name":"Flag"}]))
        .execute(&f.db)
        .await?;
    call!(
        "task_attributes_update",
        json!({"taskId":t,"taskTitle":"Task","attributes":[{"id":"flag","type":"boolean","name":"Flag","value":true}]})
    );
    call!(
        "task_comments_create",
        json!({"taskId":t,"taskTitle":"Task","content":"MCP comment"})
    );
    call!(
        "task_time_entries_create",
        json!({"taskId":t,"taskTitle":"Task","durationMinutes":9})
    );
    for (name, args) in [
        ("projects_get", json!({"projectId":p})),
        ("users_list", json!({})),
        ("project_members_list", json!({"projectId":p})),
        ("project_boards_list", json!({"projectId":p})),
        ("project_tags_list", json!({"projectId":p})),
        ("boards_get", json!({"boardId":b})),
        ("board_columns_list", json!({"boardId":b})),
        ("board_tasks_list", json!({"boardId":b})),
        ("columns_get", json!({"columnId":c})),
        ("column_tasks_list", json!({"columnId":c})),
        ("tasks_get", json!({"taskId":t})),
        ("task_subtasks_list", json!({"taskId":t})),
        ("task_comments_list", json!({"taskId":t})),
        ("task_history_list", json!({"taskId":t})),
        ("tasks_personal_list", json!({"scope":"created"})),
        ("task_attributes_get", json!({"taskId":t})),
        ("task_time_entries_list", json!({"taskId":t})),
        (
            "task_time_report_get",
            json!({"start":"2026-01-01T00:00:00Z","end":"2026-01-02T00:00:00Z"}),
        ),
    ] {
        call!(name, args);
    }
    for (name, args) in [
        (
            "tasks_delete",
            json!({"taskId":t,"taskTitle":"Task","confirm":true}),
        ),
        (
            "project_tags_delete",
            json!({"projectId":p,"projectTitle":"MCP","tagId":tag,"tagLabel":"New","confirm":true}),
        ),
        (
            "columns_delete",
            json!({"columnId":c,"columnTitle":"Column","confirm":true}),
        ),
        (
            "boards_delete",
            json!({"boardId":b,"boardTitle":"Board","confirm":true}),
        ),
        (
            "projects_delete",
            json!({"projectId":p,"projectTitle":"MCP","confirm":true}),
        ),
    ] {
        call!(name, args);
    }
    ensure!(remaining.is_empty(), "{remaining:?}");
    Ok(())
}
