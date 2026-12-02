use super::TestDb;
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::Query,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{collections::HashMap, process::Command};

pub async fn check(f: &TestDb) -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let host = format!("http://{}", listener.local_addr()?);
    let issuer = host.clone();
    let endpoint = host.clone();
    let api=Router::new().route("/config.json",get(move||async move{Json(json!({"ACCOUNTS_URL":format!("{issuer}/account"),"COLLABORATOR_URL":issuer}))}))
        .route("/account",post(move|Json(v):Json<Value>|{let ep=endpoint.clone();async move{assert_eq!(v["method"],"selectWorkspace");Json(json!({"result":{"workspace":"qa","endpoint":ep,"token":"test"}}))}}))
        .route("/api/v1/find-all/qa",get(|Query(q):Query<HashMap<String,String>>|async move{Json(if q["class"]=="tracker:class:Project"{
            json!({"dataType":"TotalArray","value":[{"_id":"p","$lookup":{"type":"config"}}],"lookupMap":{"config":{"statuses":[{"_id":"todo","name":"Imported"}]}}})
        }else{json!([{"_id":"child","title":"Imported child","parent":"root","status":"todo"},{"_id":"root","title":"Imported root","status":"todo","description":"blob"}])})}))
        .route("/rpc/{doc}",post(||async{Json(json!({"content":{"description":"{\"type\":\"doc\",\"content\":[{\"type\":\"paragraph\",\"content\":[{\"type\":\"text\",\"text\":\"Hello\"}]}]}"}}))}))
        .route("/directory",get(||async{Json(json!({"rows":[{"id":909,"login":"cli","tabel":"CLI909","initial":"Operator"}]}))}));
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let cli = |argv: &[&str]| -> Result<Value> {
        let out = Command::new(env!("CARGO_BIN_EXE_board-server"))
            .args(argv)
            .env("DATABASE_URL", f.url.as_str())
            .env("HULY_BASE_URL", &host)
            .env("HULY_WORKSPACE", "qa")
            .env("HULY_TOKEN", "test")
            .output()?;
        ensure!(
            out.status.success(),
            "CLI {argv:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(if out.stdout.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&out.stdout)?
        })
    };
    let sync = format!("--url={host}/directory");
    let dry = cli(&["sync-users", &sync, "--dry"])?;
    ensure!(dry["created"] == 1);
    let r = cli(&["sync-users", &sync])?;
    ensure!(r["created"] == 1);
    let r = cli(&["sync-users", &sync])?;
    ensure!(r["skipped"] == 1);
    let dry = cli(&[
        "import-huly-board",
        "--projectId=11",
        "--boardId=20",
        "--hulyBoardUrl=http://localhost/qa/tracker/DEMO",
        "--dry",
    ])?;
    ensure!(dry["topLevelCreated"] == 1 && dry["subtasksCreated"] == 1);
    let r = cli(&[
        "import-huly-board",
        "--projectId=11",
        "--boardId=20",
        "--hulyBoardId=DEMO",
    ])?;
    ensure!(r["subtasksCreated"] == 1);
    let rows:Vec<(String,Option<i32>,String)>=sqlx::query_as("SELECT title,parent_task_id,description FROM tasks WHERE title LIKE 'Imported %' ORDER BY id")
        .fetch_all(&f.db).await?;
    ensure!(rows.len() == 2 && rows[0].2 == "<p>Hello</p>" && rows[1].1.is_some());
    cli(&["seed"])?;
    Ok(())
}
