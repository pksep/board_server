use crate::{
    http::{ApiError, ApiResult, App},
    mcp::{Actor, Backend},
    task_fields::{INVALID, id},
};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use tower::ServiceExt;

pub struct Tools<'a> {
    pub app: &'a App,
    pub backend: &'a Backend,
    pub actor: &'a Actor,
}
const BAD: ApiError = ApiError(
    StatusCode::BAD_REQUEST,
    "Параметры инструмента расходятся с текущими данными проекта",
);
fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn named(actual: &Value, expected: &Value) -> bool {
    actual
        .as_str()
        .zip(expected.as_str())
        .is_some_and(|(a, b)| !a.is_empty() && norm(a) == norm(b))
}
fn fields(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| v.get(*k).map(|s| (k.to_string(), s.clone())))
            .collect(),
    )
}
fn array(v: &Value) -> ApiResult<&Vec<Value>> {
    v.as_array().ok_or(BAD)
}
fn unique(v: &Value) -> ApiResult<()> {
    let mut seen = HashSet::new();
    if array(v)?.iter().all(|i| seen.insert(i.to_string())) {
        Ok(())
    } else {
        Err(BAD)
    }
}
fn normalize(schema: &Value, input: &Value) -> Value {
    if let Some(props) = schema["properties"].as_object()
        && input.is_object()
    {
        let mut result = Map::new();
        for (k, prop) in props {
            if let Some(v) = input.get(k).or_else(|| prop.get("default")) {
                let mut v = normalize(prop, v);
                if matches!(
                    k.as_str(),
                    "idempotencyKey"
                        | "title"
                        | "prefix"
                        | "search"
                        | "projectTitle"
                        | "taskTitle"
                        | "boardTitle"
                        | "columnTitle"
                        | "tagLabel"
                        | "parentTaskTitle"
                        | "name"
                ) && let Some(s) = v.as_str()
                {
                    v = json!(s.trim())
                }
                result.insert(k.to_string(), v);
            }
        }
        return Value::Object(result);
    }
    if let Some(items) = input.as_array() {
        return Value::Array(
            items
                .iter()
                .map(|v| normalize(&schema["items"], v))
                .collect(),
        );
    }
    input.clone()
}

impl Tools<'_> {
    async fn request(&self, method: Method, path: String, body: Value) -> ApiResult<Value> {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/api/{path}"))
            .header("content-type", "application/json")
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .map_err(|_| BAD)?;
        req.extensions_mut().insert(self.actor.session.clone());
        req.extensions_mut().insert(crate::mcp::Delegated);
        let r = self
            .backend
            .0
            .clone()
            .oneshot(req)
            .await
            .expect("infallible board router");
        if !r.status().is_success() {
            return Err(ApiError(r.status(), "Сервер доски отклонил операцию"));
        }
        let bytes = to_bytes(r.into_body(), usize::MAX).await.map_err(|_| BAD)?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|_| BAD)
    }
    async fn get(&self, path: String) -> ApiResult<Value> {
        self.request(Method::GET, path, Value::Null).await
    }
    async fn column(&self, col: i32) -> ApiResult<Value> {
        let mut tx = self.app.db.begin().await?;
        let board = crate::columns::column_board(&mut tx, col, self.actor.session.id).await?;
        let row = crate::browse::board_columns(&mut tx, board)
            .await?
            .into_iter()
            .find(|v| v["id"] == col)
            .ok_or(BAD)?;
        tx.commit().await?;
        Ok(row)
    }
    pub async fn resource(&self, uri: &str) -> ApiResult<Value> {
        if uri == "projects://accessible" {
            return self.get("projects".to_string()).await;
        }
        let id = uri
            .strip_prefix("project://")
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|v| *v > 0)
            .ok_or(BAD)?;
        self.get(format!("projects/{id}")).await
    }
    pub async fn call(&self, name: &str, schema: &Value, input: Value) -> ApiResult<Value> {
        if !input.is_object() {
            return Err(INVALID);
        }
        let input = normalize(schema, &input);
        // The catalog is compiled from the published tool schema, never from client-supplied schema data.
        if !jsonschema::options()
            .should_validate_formats(true)
            .build(schema)
            .map_err(|_| BAD)?
            .is_valid(&input)
        {
            return Err(INVALID);
        }
        for (key, v) in input.as_object().unwrap() {
            if key.ends_with("Ids") {
                unique(v)?;
            }
        }
        if let Some(key) = input["idempotencyKey"].as_str() {
            run_operation(
                &self.app.db,
                self.actor,
                name,
                key,
                &input,
                self.write(name, &input),
            )
            .await
        } else {
            self.read(name, &input).await
        }
    }
    async fn attributes(&self, task: &Value) -> ApiResult<(i32, Value)> {
        let col = self.column(id(&task["columnId"])?).await?;
        let board = self.get(format!("boards/{}", id(&col["boardId"])?)).await?;
        let project = id(&board["projectId"])?;
        let p = self.get(format!("projects/{project}")).await?;
        let mut defs = p["taskAttributeDefinitions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for def in &mut defs {
            let v = task["customAttributeValues"]
                .get(def["id"].as_str().ok_or(BAD)?)
                .cloned()
                .unwrap_or(Value::Null);
            def["hasValue"] =
                json!(!(v.is_null() || v == "" || v.as_array().is_some_and(Vec::is_empty)));
            def["value"] = v;
        }
        Ok((
            project,
            json!({"taskId":task["id"],"taskTitle":task["title"],"projectId":project,"projectTitle":p["title"],"attributes":defs}),
        ))
    }
    async fn erp_comment(&self, task: i32, write: bool, input: &Value) -> ApiResult<Value> {
        let base = self
            .app
            .auth
            .erp
            .as_deref()
            .map(crate::mcp::api_base)
            .ok_or(ApiError(StatusCode::BAD_GATEWAY, "ERP недоступен"))?;
        let req = if write {
            let mut data = fields(input, &["content", "threadId", "answerCommentId"]);
            data["entityType"] = "tasks".into();
            data["entityId"] = task.into();
            self.app
                .auth
                .client
                .post(format!("{base}/comments/create"))
                .json(&data)
        } else {
            self.app
                .auth
                .client
                .get(format!("{base}/comments/by-entity/tasks/{task}"))
                .query(&[("limit", &input["limit"]), ("page", &input["page"])])
        };
        let res = req
            .bearer_auth(self.actor.session.access_token.as_deref().ok_or(BAD)?)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "Сервис комментариев недоступен"))?;
        if !res.status().is_success() {
            return Err(ApiError(
                res.status(),
                "ERP отклонил операцию с комментарием",
            ));
        }
        res.json().await.map_err(|_| BAD)
    }
    async fn read(&self, name: &str, a: &Value) -> ApiResult<Value> {
        let (p, b, c, t) = (&a["projectId"], &a["boardId"], &a["columnId"], &a["taskId"]);
        let query = |keys: &[&str]| -> String {
            let mut url = reqwest::Url::parse("http://localhost/").unwrap();
            for k in keys {
                if let Some(v) = a.get(*k) {
                    url.query_pairs_mut().append_pair(
                        k,
                        &v.as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| v.to_string()),
                    );
                }
            }
            url.query().unwrap_or("").to_string()
        };
        match name {
            "projects_list" | "users_list" => {
                let (path, keys) = if name == "projects_list" {
                    ("projects", &["title", "prefix", "description"])
                } else {
                    ("users/list", &["initial", "login", "serviceNumber"])
                };
                let mut rows = self.get(path.into()).await?;
                if let Some(s) = a["search"].as_str() {
                    let search = s.to_lowercase();
                    rows.as_array_mut().ok_or(BAD)?.retain(|v| {
                        keys.iter().any(|k| {
                            v[*k]
                                .as_str()
                                .is_some_and(|s| s.to_lowercase().contains(&search))
                        })
                    })
                }
                Ok(rows)
            }
            "projects_get" => self.get(format!("projects/{p}")).await,
            "project_members_list" => {
                Ok(self.get(format!("projects/{p}")).await?["members"].clone())
            }
            "project_boards_list" => self.get(format!("projects/{p}/boards")).await,
            "project_tags_list" => self.get(format!("projects/{p}/tags")).await,
            "boards_get" => self.get(format!("boards/{b}")).await,
            "board_columns_list" => self.get(format!("boards/{b}/columns")).await,
            "board_tasks_list" => self.get(format!("boards/{b}/tasks")).await,
            "columns_get" => self.column(id(c)?).await,
            "column_tasks_list" => self.get(format!("columns/{c}/tasks")).await,
            "tasks_by_number_list" => {
                let code = a["number"].as_str().ok_or(INVALID)?;
                let (prefix, digits) = match code.rsplit_once('-') {
                    Some((prefix, digits)) => (Some(prefix), digits),
                    None => (None, code),
                };
                let number = digits.parse::<i32>().map_err(|_| INVALID)?;
                crate::tasks::by_number(&self.app.db, self.actor.session.id, number, prefix).await
            }
            "tasks_get" => self.get(format!("tasks/{t}")).await,
            "task_subtasks_list" => self.get(format!("tasks/{t}/subtasks")).await,
            "task_history_list" | "task_time_entries_list" => {
                self.get(format!(
                    "tasks/{t}/{}?{}",
                    if name == "task_history_list" {
                        "history"
                    } else {
                        "time-entries"
                    },
                    query(&["limit", "beforeId"])
                ))
                .await
            }
            "task_time_report_get" => {
                let mut r = self
                    .get(format!(
                        "tasks/time-report?{}",
                        query(&["limit", "beforeId", "start", "end"])
                    ))
                    .await?;
                r["currentUserId"] = self.actor.session.id.into();
                Ok(r)
            }
            "tasks_personal_list" => {
                self.get(format!(
                    "tasks/personal?{}",
                    query(&["scope", "limit", "offset"])
                ))
                .await
            }
            "task_comments_list" => {
                self.get(format!("tasks/{t}")).await?;
                self.erp_comment(id(t)?, false, a).await
            }
            "task_attributes_get" => {
                let task = self.get(format!("tasks/{t}")).await?;
                Ok(self.attributes(&task).await?.1)
            }
            _ => Err(BAD),
        }
    }
    async fn names(&self, ids: &Value, names: &Value) -> ApiResult<()> {
        if ids.is_null() && names.is_null() {
            return Ok(());
        }
        let (ids, names) = (array(ids)?, array(names)?);
        if ids.len() != names.len() {
            return Err(BAD);
        }
        let users = self.get("users/list".into()).await?;
        for (i, n) in ids.iter().zip(names) {
            let u = array(&users)?.iter().find(|u| &u["id"] == i).ok_or(BAD)?;
            if !["login", "serviceNumber", "initial"]
                .iter()
                .any(|k| named(&u[*k], n))
            {
                return Err(BAD);
            }
        }
        Ok(())
    }
    async fn ordered(&self, path: String, ids: &Value, names: &Value) -> ApiResult<()> {
        let rows = self.get(path).await?;
        let rows = array(&rows)?;
        let (ids, names) = (array(ids)?, array(names)?);
        if rows.len() != ids.len() || ids.len() != names.len() {
            return Err(BAD);
        }
        for (i, n) in ids.iter().zip(names) {
            if !rows.iter().any(|v| &v["id"] == i && named(&v["title"], n)) {
                return Err(BAD);
            }
        }
        Ok(())
    }
    async fn write(&self, name: &str, a: &Value) -> ApiResult<(Value, Option<i32>)> {
        let (p, b, c, t, tag) = (
            &a["projectId"],
            &a["boardId"],
            &a["columnId"],
            &a["taskId"],
            &a["tagId"],
        );
        let mut project = id(p).ok();
        if a.get("projectTitle").is_some() {
            let row = self.get(format!("projects/{p}")).await?;
            if !named(&row["title"], &a["projectTitle"]) {
                return Err(BAD);
            }
        }
        if a.get("boardTitle").is_some() {
            let row = self.get(format!("boards/{b}")).await?;
            if !named(&row["title"], &a["boardTitle"]) {
                return Err(BAD);
            }
            project = Some(id(&row["projectId"])?);
        }
        let mut task = Value::Null;
        if a.get("taskTitle").is_some() || a.get("parentTaskTitle").is_some() {
            let (id, title) = if a.get("taskTitle").is_some() {
                (t, &a["taskTitle"])
            } else {
                (&a["parentTaskId"], &a["parentTaskTitle"])
            };
            task = self.get(format!("tasks/{id}")).await?;
            if !named(&task["title"], title) {
                return Err(BAD);
            }
            project = Some(
                self.project_of_column(crate::task_fields::id(&task["columnId"])?)
                    .await?,
            );
        }
        if a.get("columnTitle").is_some() {
            let row = self.column(id(c)?).await?;
            if !named(&row["title"], &a["columnTitle"]) {
                return Err(BAD);
            }
            project = Some(self.project_of_column(id(c)?).await?);
        }
        self.names(&a["membersIds"], &a["memberNames"]).await?;
        self.names(&a["assigneeIds"], &a["assigneeNames"]).await?;
        if a.get("tagLabel").is_some() || a.get("tagIds").is_some() || a.get("tagLabels").is_some()
        {
            let tags = self
                .get(format!("projects/{}/tags", project.ok_or(BAD)?))
                .await?;
            let labeled = |i: &Value, n: &Value| {
                tags.as_array()
                    .is_some_and(|rows| rows.iter().any(|v| &v["id"] == i && named(&v["label"], n)))
            };
            if a.get("tagLabel").is_some() && !labeled(tag, &a["tagLabel"]) {
                return Err(BAD);
            }
            if a.get("tagIds").is_some() || a.get("tagLabels").is_some() {
                let ids = array(&a["tagIds"])?;
                let labels = array(&a["tagLabels"])?;
                if ids.len() != labels.len() || !ids.iter().zip(labels).all(|(i, n)| labeled(i, n))
                {
                    return Err(BAD);
                }
            }
        }
        let task_keys = [
            "title",
            "description",
            "priority",
            "dueDate",
            "assigneeIds",
            "tagIds",
            "approvalStatus",
            "parentTaskId",
        ];
        let (method, path, body) = match name {
            "projects_create" => (
                Method::POST,
                "projects".into(),
                fields(a, &["title", "prefix", "description", "membersIds"]),
            ),
            "projects_update" | "project_members_update" => (
                Method::PUT,
                format!("projects/{p}"),
                fields(a, &["title", "description", "membersIds"]),
            ),
            "boards_create" => {
                let dto = fields(a, &["title", "startDate", "endDate"]);
                crate::boards::CreateBoardInput::parse(&dto)?;
                (Method::POST, format!("projects/{p}/boards"), dto)
            }
            "boards_update" => (
                Method::PUT,
                format!("boards/{b}"),
                fields(a, &["title", "startDate", "endDate"]),
            ),
            "columns_create" => (
                Method::POST,
                format!("boards/{b}/columns"),
                fields(a, &["title", "color"]),
            ),
            "columns_update" => (
                Method::PUT,
                format!("columns/{c}"),
                fields(a, &["title", "color"]),
            ),
            "project_tags_create" => (
                Method::POST,
                format!("projects/{p}/tags"),
                fields(a, &["label", "color", "description"]),
            ),
            "project_tags_update" => (
                Method::PUT,
                format!("tags/{tag}"),
                fields(a, &["label", "color", "description"]),
            ),
            "tasks_create" => (
                Method::POST,
                format!("columns/{c}/tasks"),
                fields(a, &task_keys),
            ),
            "subtasks_create" => {
                let mut body = fields(a, &task_keys);
                body.as_object_mut().unwrap().remove("parentTaskId");
                (
                    Method::POST,
                    format!("tasks/{}/subtasks", a["parentTaskId"]),
                    body,
                )
            }
            "tasks_update" => (Method::PUT, format!("tasks/{t}"), fields(a, &task_keys)),
            "tasks_move" => (
                Method::PATCH,
                format!("tasks/{t}/move"),
                fields(a, &["columnId", "order"]),
            ),
            "task_time_entries_create" => (
                Method::POST,
                format!("tasks/{t}/time-entries"),
                fields(a, &["durationMinutes", "comment"]),
            ),
            "task_comments_create" => {
                return Ok((self.erp_comment(id(t)?, true, a).await?, project));
            }
            "task_attributes_update" => {
                let (_, attrs) = self.attributes(&task).await?;
                let mut edits = Map::new();
                for attr in array(&a["attributes"])? {
                    let def = array(&attrs["attributes"])?
                        .iter()
                        .find(|v| v["id"] == attr["id"])
                        .ok_or(BAD)?;
                    if def["type"] != attr["type"] || !named(&def["name"], &attr["name"]) {
                        return Err(BAD);
                    }
                    if attr["type"] == "participants" && attr["value"].is_array() {
                        self.names(&attr["value"], &attr["participantNames"])
                            .await?
                    }
                    if edits
                        .insert(
                            attr["id"].as_str().ok_or(BAD)?.into(),
                            attr["value"].clone(),
                        )
                        .is_some()
                    {
                        return Err(BAD);
                    }
                }
                (
                    Method::PUT,
                    format!("tasks/{t}"),
                    json!({"customAttributeChanges":edits}),
                )
            }
            "projects_favorite_set" => {
                let pr = id(p)?;
                let mut db = self.app.db.begin().await?;
                crate::browse::access(&mut db, pr, self.actor.session.id).await?;
                sqlx::query("SELECT pg_advisory_xact_lock($1,$2)")
                    .bind(pr)
                    .bind(self.actor.session.id)
                    .execute(&mut *db)
                    .await?;
                let desired = a["isFavorite"].as_bool().ok_or(BAD)?;
                let sql = if desired {
                    r#"INSERT INTO user_favorites(project_id,user_id,"createdAt","updatedAt") SELECT $1,$2,now(),now() WHERE NOT EXISTS(SELECT FROM user_favorites WHERE project_id=$1 AND user_id=$2)"#
                } else {
                    "DELETE FROM user_favorites WHERE project_id=$1 AND user_id=$2"
                };
                sqlx::query(sql)
                    .bind(pr)
                    .bind(self.actor.session.id)
                    .execute(&mut *db)
                    .await?;
                db.commit().await?;
                return Ok((json!({"isFavorite":desired}), project));
            }
            "projects_reorder" | "boards_reorder" | "columns_reorder" => {
                let (path, k, titles) = match name {
                    "projects_reorder" => ("projects".into(), "projectIds", "projectTitles"),
                    "boards_reorder" => (format!("projects/{p}/boards"), "boardIds", "boardTitles"),
                    _ => (format!("boards/{b}/columns"), "columnIds", "columnTitles"),
                };
                self.ordered(path.clone(), &a[k], &a[titles]).await?;
                self.request(
                    Method::PATCH,
                    format!("{path}/reorder"),
                    json!({"ids":a[k]}),
                )
                .await?;
                let value = match name {
                    "projects_reorder" => json!({"reordered":true,"projectTitles":a[titles]}),
                    "boards_reorder" => json!({"reordered":true,"projectId":p,"boardIds":a[k]}),
                    _ => json!({"reordered":true,"boardId":b,"columnIds":a[k]}),
                };
                return Ok((value, project));
            }
            "projects_delete"
            | "project_tags_delete"
            | "boards_delete"
            | "columns_delete"
            | "tasks_delete" => {
                if a["confirm"] != true {
                    return Err(BAD);
                }
                let (resource, entity, key, reference) = match name {
                    "projects_delete" => ("projects", p, "projectId", p),
                    "project_tags_delete" => ("tags", tag, "tagLabel", &a["tagLabel"]),
                    "boards_delete" => ("boards", b, "boardId", b),
                    "columns_delete" => ("columns", c, "columnId", c),
                    _ => ("tasks", t, "taskId", t),
                };
                self.request(Method::DELETE, format!("{resource}/{entity}"), Value::Null)
                    .await?;
                return Ok((json!({"deleted":true,(key):reference}), project));
            }
            _ => return Err(BAD),
        };
        if method == Method::PUT && body.as_object().is_none_or(Map::is_empty) {
            return Err(BAD);
        }
        let result = self.request(method, path, body).await?;
        if name == "projects_create" {
            project = Some(id(&result["id"])?);
        }
        Ok((result, project))
    }
    async fn project_of_column(&self, c: i32) -> ApiResult<i32> {
        let col = self.column(c).await?;
        let b = self.get(format!("boards/{}", col["boardId"])).await?;
        id(&b["projectId"])
    }
}

async fn run_operation(
    db: &sqlx::PgPool,
    actor: &Actor,
    name: &str,
    key: &str,
    input: &Value,
    operation: impl Future<Output = ApiResult<(Value, Option<i32>)>>,
) -> ApiResult<Value> {
    let hash = format!("{:x}", Sha256::digest(input.to_string()));
    let op:Option<i64>=sqlx::query_scalar("INSERT INTO mcp_project_operations(actor_user_id,client_id,tool_name,idempotency_key,request_hash)
                VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING RETURNING id")
                .bind(actor.session.id).bind(&actor.client).bind(name).bind(key).bind(&hash).fetch_optional(db).await?;
    let Some(op) = op else {
        let (old,status,result,err)=sqlx::query_as::<_,(String,String,Option<Value>,Option<Value>)>("SELECT request_hash,status,result,error FROM mcp_project_operations WHERE actor_user_id=$1 AND client_id=$2 AND tool_name=$3 AND idempotency_key=$4")
                    .bind(actor.session.id).bind(&actor.client).bind(name).bind(key).fetch_one(db).await?;
        if old != hash || status == "pending" {
            return Err(ApiError(StatusCode::CONFLICT, "Ключ операции уже занят"));
        }
        if status == "completed" {
            return Ok(result.unwrap_or(Value::Null));
        }
        let status = err
            .and_then(|e| e["status"].as_u64())
            .and_then(|s| StatusCode::from_u16(s as u16).ok())
            .unwrap_or(StatusCode::CONFLICT);
        return Err(ApiError(status, "Предыдущий вызов завершился ошибкой"));
    };
    match operation.await {
        Ok((value, project)) => {
            sqlx::query(r#"UPDATE mcp_project_operations SET status='completed',result=$2,project_id=$3,"updatedAt"=now() WHERE id=$1"#).bind(op).bind(&value).bind(project).execute(db).await?;
            Ok(value)
        }
        Err(e) => {
            sqlx::query(r#"UPDATE mcp_project_operations SET status='failed',error=$2,"updatedAt"=now() WHERE id=$1"#)
                    .bind(op).bind(json!({"status":e.0.as_u16(),"message":e.1})).execute(db).await?;
            Err(e)
        }
    }
}
#[cfg(test)]
mod operation_reference;
