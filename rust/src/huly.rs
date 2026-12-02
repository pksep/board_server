use crate::admin::flag;
use anyhow::{Context, Result, ensure};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    env,
};
fn reference(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(_) => reference(&v["_id"]),
        _ => None,
    }
}
fn board_ref(args: &[String]) -> Result<String> {
    if let Some(s) = flag(args, "hulyBoardId") {
        ensure!(!s.is_empty(), "Empty board ID");
        return Ok(s.into());
    }
    let u =
        Url::parse(flag(args, "hulyBoardUrl").context("Provide --hulyBoardId or --hulyBoardUrl")?)?;
    for key in ["board", "project", "identifier"] {
        if let Some((_, v)) = u.query_pairs().find(|(k, _)| k == key) {
            return Ok(v.into_owned());
        }
    }
    let path: Vec<_> = u
        .path_segments()
        .context("Invalid board URL")?
        .filter(|s| !s.is_empty())
        .collect();
    Ok(path
        .windows(2)
        .find(|p| p[0] == "tracker")
        .map(|p| p[1])
        .or(path.last().copied())
        .context("Missing project in URL")?
        .to_string())
}
fn http_base(raw: &str) -> String {
    raw.trim_end_matches('/')
        .replacen("wss://", "https://", 1)
        .replacen("ws://", "http://", 1)
}
async fn account(
    http: &Client,
    url: &str,
    token: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Value> {
    let mut req = http
        .post(url)
        .json(&json!({"method":method,"params":params}));
    if let Some(t) = token {
        req = req.bearer_auth(t)
    }
    let msg: Value = req.send().await?.error_for_status()?.json().await?;
    ensure!(
        msg.get("error").is_none() && !msg["result"].is_null(),
        "Huly account operation failed"
    );
    Ok(msg["result"].clone())
}
struct Source {
    client: Client,
    endpoint: String,
    workspace: String,
    token: String,
    collaborator: Option<String>,
}
impl Source {
    async fn connect() -> Result<Self> {
        let base = env::var("HULY_BASE_URL").or_else(|_| env::var("HULY_URL"))?;
        let workspace = env::var("HULY_WORKSPACE")?;
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let conf: Value = http
            .get(format!("{}/config.json", base.trim_end_matches('/')))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let accounts = conf["ACCOUNTS_URL"]
            .as_str()
            .context("Missing Huly accounts URL")?;
        let token = if let Ok(s) = env::var("HULY_TOKEN") {
            s
        } else {
            let account = account(
                &http,
                accounts,
                None,
                "login",
                json!({"email":env::var("HULY_EMAIL")?,"password":env::var("HULY_PASSWORD")?}),
            )
            .await?;
            account["token"]
                .as_str()
                .context("Huly login failed")?
                .into()
        };
        let selected = account(
            &http,
            accounts,
            Some(&token),
            "selectWorkspace",
            json!({"workspaceUrl":workspace,"kind":"external","externalRegions":[]}),
        )
        .await?;
        Ok(Self {
            client: http,
            endpoint: http_base(
                selected["endpoint"]
                    .as_str()
                    .context("Workspace endpoint")?,
            ),
            workspace: selected["workspace"]
                .as_str()
                .context("Workspace ID")?
                .to_string(),
            token: selected["token"]
                .as_str()
                .context("Workspace token")?
                .to_string(),
            collaborator: conf["COLLABORATOR_URL"].as_str().map(http_base),
        })
    }
    async fn find(&self, class: &str, q: Value, options: Value) -> Result<Vec<Value>> {
        let res: Value = self
            .client
            .get(format!(
                "{}/api/v1/find-all/{}",
                self.endpoint, self.workspace
            ))
            .bearer_auth(&self.token)
            .query(&[
                ("class", class.to_string()),
                ("query", q.to_string()),
                ("options", options.to_string()),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(res.get("error").is_none(), "Huly query failed");
        let mut rows = res
            .as_array()
            .or_else(|| res["value"].as_array())
            .context("Expected Huly documents")?
            .clone();
        for row in &mut rows {
            if let Some(lookup) = row.get_mut("$lookup").and_then(Value::as_object_mut) {
                for v in lookup.values_mut() {
                    if let Some(s) = v.as_str()
                        && let Some(doc) = res["lookupMap"].get(s)
                    {
                        *v = doc.clone();
                    }
                }
            }
        }
        Ok(rows)
    }
    async fn description(&self, issue: &Value) -> Result<String> {
        if issue["description"].is_null() {
            return Ok(String::new());
        }
        let collab = self
            .collaborator
            .as_ref()
            .context("Missing Huly collaborator URL")?;
        let key = format!(
            "{}|{}|{}|description",
            self.workspace,
            issue["_class"].as_str().unwrap_or("tracker:class:Issue"),
            issue["_id"].as_str().context("Missing issue ID")?
        );
        let mut url = Url::parse(&format!("{collab}/rpc/"))?;
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("Invalid collaborator URL"))?
            .pop_if_empty()
            .push(&key);
        let msg: Value = self
            .client
            .post(url)
            .bearer_auth(&self.token)
            .json(&json!({"method":"getContent","payload":{"source":issue["description"]}}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let markup = msg["content"]["description"]
            .as_str()
            .context("Missing issue description")?;
        if markup.is_empty() {
            return Ok(String::new());
        }
        let node: Value = serde_json::from_str(markup)?;
        Ok(html(&node))
    }
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
fn html(v: &Value) -> String {
    let inner: String = v["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(html)
        .collect();
    match v["type"].as_str() {
        Some("text") => {
            let mut text = escape(v["text"].as_str().unwrap_or(""));
            for m in v["marks"].as_array().into_iter().flatten() {
                match m["type"].as_str() {
                    Some("bold") => text = format!("<strong>{text}</strong>"),
                    Some("italic") => text = format!("<em>{text}</em>"),
                    Some("code") => text = format!("<code>{text}</code>"),
                    Some("link") => {
                        if let Some(link) = m["attrs"]["href"]
                            .as_str()
                            .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
                        {
                            text = format!("<a href=\"{}\">{text}</a>", escape(link))
                        }
                    }
                    _ => (),
                }
            }
            text
        }
        Some("paragraph") => format!("<p>{inner}</p>"),
        Some("hardBreak" | "hard_break") => "<br/>".into(),
        Some("bulletList") => format!("<ul>{inner}</ul>"),
        Some("orderedList") => format!("<ol>{inner}</ol>"),
        Some("listItem") => format!("<li>{inner}</li>"),
        Some("heading") => {
            let level = v["attrs"]["level"].as_u64().unwrap_or(2).clamp(1, 6);
            format!("<h{level}>{inner}</h{level}>")
        }
        _ => inner,
    }
}
struct Issue {
    key: String,
    title: String,
    description: String,
    status: String,
    parent: Option<String>,
}
pub async fn import(db: &PgPool, args: &[String]) -> Result<()> {
    let target = |k| -> Result<i32> {
        let i = flag(args, k).context("Missing target ID")?.parse()?;
        ensure!(i > 0, "Invalid target ID");
        Ok(i)
    };
    let (project, board, refid) = (target("projectId")?, target("boardId")?, board_ref(args)?);
    let source = Source::connect().await?;
    let opts = json!({"limit":1,"lookup":{"type":"task:class:ProjectType"}});
    let mut projects = source
        .find(
            "tracker:class:Project",
            json!({"identifier":refid}),
            opts.clone(),
        )
        .await?;
    if projects.is_empty() {
        projects = source
            .find("tracker:class:Project", json!({"_id":refid}), opts)
            .await?
    }
    let p = projects.first().context("Huly project not found")?;
    let docs = source
        .find(
            "tracker:class:Issue",
            json!({"space":p["_id"]}),
            json!({"limit":5000,"sort":{"rank":1}}),
        )
        .await?;
    let mut cols = vec![];
    let mut seen = HashSet::new();
    for s in p["$lookup"]["type"]["statuses"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(docs.iter().map(|t| &t["status"]))
    {
        let Some(id) = reference(s) else { continue };
        if seen.insert(id.clone()) {
            let title = ["name", "label", "title", "identifier"]
                .iter()
                .find_map(|k| s[*k].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Статус {}", cols.len() + 1));
            cols.push((id, title));
        }
    }
    if cols.is_empty() {
        cols.push(("unknown".into(), "Без статуса".into()))
    }
    let mut issues = vec![];
    let mut keys = HashSet::new();
    for v in &docs {
        let key = reference(&v["_id"]).context("Missing issue ID")?;
        ensure!(keys.insert(key.clone()), "Duplicate Huly issue");
        let description = match source.description(v).await {
            Ok(s) => s,
            Err(_) => {
                eprintln!("Описание задачи {key} недоступно");
                String::new()
            }
        };
        issues.push(Issue {
            key,
            title: v["title"].as_str().unwrap_or("(без названия)").into(),
            status: reference(&v["status"]).unwrap_or_else(|| cols[0].0.clone()),
            description,
            parent: v["parents"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(reference)
                .or_else(|| reference(&v["parent"])),
        });
    }
    let mut tx = db.begin().await?;
    let owner:i32=sqlx::query_scalar(r#"SELECT p.created_by_id FROM projects p JOIN boards b ON b.project_id=p.id WHERE b.id=$1 AND p.id=$2 AND b."deletedAt" IS NULL AND p."deletedAt" IS NULL FOR NO KEY UPDATE OF p,b"#)
        .bind(board).bind(project).fetch_optional(&mut *tx).await?.context("Target board does not belong to project")?;
    let actor = flag(args, "userId")
        .map(str::parse)
        .transpose()?
        .unwrap_or(owner);
    let mut existing:Vec<i32>=sqlx::query_scalar(r#"SELECT id FROM board_columns WHERE board_id=$1 AND "deletedAt" IS NULL ORDER BY "order","createdAt",id FOR UPDATE"#).bind(board).fetch_all(&mut *tx).await?;
    let reused = existing.len().min(cols.len());
    let mut map = HashMap::new();
    let dry = args.iter().any(|s| s == "--dry");
    for (i, (key, title)) in cols.iter().enumerate() {
        if dry && i == existing.len() {
            existing.push(-(i as i32 + 1));
        }
        if i == existing.len() {
            existing.push(sqlx::query_scalar(r#"INSERT INTO board_columns(board_id,title,"order","createdAt","updatedAt") VALUES($1,$2,$3,now(),now()) RETURNING id"#).bind(board).bind(title).bind(i as i32).fetch_one(&mut *tx).await?)
        }
        map.insert(key.clone(), existing[i]);
    }
    if !dry {
        sqlx::query(r#"UPDATE board_columns c SET "order"=pos-1 FROM unnest($1::int[]) WITH ORDINALITY v(id,pos) WHERE c.id=v.id"#).bind(existing).execute(&mut *tx).await?;
    }
    let mut todo: Vec<_> = issues
        .iter()
        .filter(|t| t.parent.is_none())
        .rev()
        .chain(issues.iter().filter(|t| t.parent.is_some()))
        .collect();
    let mut done = HashMap::new();
    let (mut roots, mut children) = (0, 0);
    while !todo.is_empty() {
        let mut later = vec![];
        for issue in todo {
            let (parent, col) = match &issue.parent {
                Some(k) => match done.get(k) {
                    Some(&(id, col)) => (Some(id), col),
                    None => {
                        later.push(issue);
                        continue;
                    }
                },
                None => (None, *map.get(&issue.status).context("Missing status")?),
            };
            if dry {
                let id = -(done.len() as i32 + 1);
                done.insert(issue.key.clone(), (id, col));
                if parent.is_none() {
                    roots += 1
                } else {
                    children += 1
                }
                continue;
            }
            let num = crate::task_write::allocate(&mut tx, project, 1)
                .await
                .map_err(|e| anyhow::anyhow!("{}", e.1))?;
            if parent.is_none() {
                sqlx::query(r#"UPDATE tasks SET "order"="order"+1 WHERE column_id=$1 AND parent_task_id IS NULL AND "deletedAt" IS NULL"#).bind(col).execute(&mut *tx).await?;
                roots += 1;
            } else {
                children += 1;
            }
            let id:i32=sqlx::query_scalar(r#"INSERT INTO tasks(task_number,title,description,column_id,parent_task_id,"order",created_by_id,controller_ids,"createdAt","updatedAt")
                VALUES($1,$2,$3,$4,$5,0,$6,ARRAY[$6],now(),now()) RETURNING id"#).bind(num).bind(&issue.title).bind(&issue.description).bind(col).bind(parent).bind(actor).fetch_one(&mut *tx).await?;
            done.insert(issue.key.clone(), (id, col));
        }
        ensure!(
            later.is_empty()
                || later
                    .iter()
                    .any(|i| i.parent.as_ref().is_some_and(|k| done.contains_key(k))),
            "Unresolved parent or cycle. Import rolled back"
        );
        todo = later;
    }
    if dry {
        tx.rollback().await?
    } else {
        crate::planning::invalidate(&mut tx).await?;
        tx.commit().await?
    }
    println!(
        "{}",
        json!({"columnsCreated":cols.len()-reused,"columnsReused":reused,"topLevelCreated":roots,"subtasksCreated":children,"skippedSubtasks":0,"errors":[],"dryRun":dry})
    );
    Ok(())
}
