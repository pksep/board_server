use crate::{
    browse::{PROJECT_MISSING, dates},
    http::{ApiError, ApiResult, Db, User},
    planning,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
const INVALID: ApiError = ApiError(StatusCode::BAD_REQUEST, "Некорректные настройки проекта");

fn ids(v: &Value) -> ApiResult<Vec<i32>> {
    let values: Vec<i32> = serde_json::from_value(v.clone()).map_err(|_| INVALID)?;
    let mut seen = HashSet::new();
    if values.iter().any(|&n| n <= 0 || !seen.insert(n)) {
        return Err(INVALID);
    }
    Ok(values)
}

fn optional_ids(v: &Value) -> ApiResult<Vec<i32>> {
    if v.is_null() { Ok(vec![]) } else { ids(v) }
}

fn definitions(v: &Value) -> ApiResult<Value> {
    let rows = v.as_array().ok_or(INVALID)?;
    if rows.len() > 50 {
        return Err(INVALID);
    }
    let mut names = HashSet::new();
    let mut keys = HashSet::new();
    let mut normalized = Vec::new();
    for row in rows {
        let key = row["id"].as_str().ok_or(INVALID)?;
        let name = row["name"]
            .as_str()
            .filter(|s| s.chars().count() <= 100)
            .ok_or(INVALID)?
            .trim();
        let kind = row["type"].as_str().ok_or(INVALID)?;
        if key.is_empty()
            || key.len() > 64
            || !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            || name.is_empty()
            || !matches!(
                kind,
                "boolean" | "participants" | "date" | "text" | "number"
            )
            || !keys.insert(key)
            || !names.insert(name.to_lowercase())
        {
            return Err(INVALID);
        }
        normalized.push(json!({"id":key,"name":name,"type":kind}));
    }
    Ok(json!(normalized))
}

fn check_scope(
    scope: &Value,
    board: Option<i32>,
    valid_user: impl Fn(&i32) -> bool,
    valid_column: impl Fn(Option<i32>, &i32) -> bool,
) -> ApiResult<()> {
    if !scope.is_object() {
        return Err(INVALID);
    }
    let valid_col = |id: &i32| valid_column(board, id);
    for role in ["assignee", "responsible", "controller", "otherMember"] {
        let rules = &scope[role];
        if rules.is_null() {
            continue;
        }
        if !rules.is_object()
            || !(rules["canEditAttributes"].is_null() || rules["canEditAttributes"].is_boolean())
        {
            return Err(INVALID);
        }
        for key in ["moveToColumnIds", "moveFromColumnIds"] {
            if !optional_ids(&rules[key])?.iter().all(valid_col) {
                return Err(INVALID);
            }
        }
    }
    if !optional_ids(&scope["createUserIds"])?
        .iter()
        .all(&valid_user)
    {
        return Err(INVALID);
    }
    if let Some(rules) = scope.get("createRules").filter(|v| !v.is_null()) {
        for rule in rules.as_array().ok_or(INVALID)? {
            let users = ids(&rule["userIds"])?;
            let allowed = ids(&rule["columnIds"])?;
            if users.is_empty()
                || allowed.is_empty()
                || !users.iter().all(&valid_user)
                || !allowed.iter().all(valid_col)
            {
                return Err(INVALID);
            }
        }
    }
    Ok(())
}

async fn references(
    db: &mut PgConnection,
    project: i32,
    people: &HashSet<i32>,
    permission: &Value,
    chosen: &[i32],
) -> ApiResult<()> {
    if permission.is_null() && chosen.is_empty() {
        return Ok(());
    }
    let boards: Vec<i32> = sqlx::query_scalar("SELECT id FROM boards WHERE project_id=$1")
        .bind(project)
        .fetch_all(&mut *db)
        .await?;
    let cols: HashMap<i32, i32> = sqlx::query_as::<_, (i32, i32)>(
        "SELECT id,board_id FROM board_columns WHERE board_id=ANY($1)",
    )
    .bind(&boards)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    if !chosen.iter().all(|id| cols.contains_key(id)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Колонки должны относиться к этому проекту",
        ));
    }
    if permission.is_null() {
        return Ok(());
    }
    validate_permissions(
        permission,
        |id| people.contains(id),
        |id| boards.contains(&id),
        |scope, id| {
            cols.get(id)
                .is_some_and(|board| scope.is_none_or(|s| s == *board))
        },
    )?;
    Ok(())
}

fn validate_permissions(
    permission: &Value,
    user: impl Fn(&i32) -> bool,
    board: impl Fn(i32) -> bool,
    column: impl Fn(Option<i32>, &i32) -> bool,
) -> Result<(), crate::validation::Violation> {
    let validate = || -> ApiResult<()> {
        check_scope(permission, None, &user, &column)?;
        if let Some(scopes) = permission.get("boards").filter(|v| !v.is_null()) {
            let mut seen = HashSet::new();
            for scope in scopes.as_array().ok_or(INVALID)? {
                let id = scope["boardId"]
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or(INVALID)?;
                if id <= 0 || !board(id) || !seen.insert(id) {
                    return Err(INVALID);
                }
                check_scope(scope, Some(id), &user, &column)?;
            }
        }
        Ok(())
    };
    validate().map_err(|_| crate::validation::Violation {
        field: "taskPermissions",
        constraint: "validateNested",
        message: INVALID.1,
    })
}

fn restrict(scope: &mut Value, members: &HashSet<i32>) {
    let retained = |v: &Value| {
        v.as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .is_some_and(|id| members.contains(&id))
    };
    if let Some(users) = scope.get_mut("createUserIds").and_then(Value::as_array_mut) {
        users.retain(retained)
    }
    if let Some(rules) = scope.get_mut("createRules").and_then(Value::as_array_mut) {
        for rule in rules.iter_mut() {
            if let Some(ids) = rule.get_mut("userIds").and_then(Value::as_array_mut) {
                ids.retain(retained)
            }
        }
        rules.retain(|r| r["userIds"].as_array().is_some_and(|v| !v.is_empty()));
    }
}

fn production_visibility(body: &Value) -> Result<Option<bool>, crate::validation::Violation> {
    body.get("showInProduction")
        .map(|v| {
            v.as_bool().ok_or(crate::validation::Violation {
                field: "showInProduction",
                constraint: "isBoolean",
                message: INVALID.1,
            })
        })
        .transpose()
}

#[cfg(test)]
mod reference;

fn properties(body: &Value) -> ApiResult<()> {
    if !body.is_object() {
        return Err(INVALID);
    }
    for (key, max) in [("title", 255), ("description", 10000)] {
        if let Some(v) = body.get(key)
            && !(key == "description" && v.is_null())
            && !v
                .as_str()
                .is_some_and(|s| s.chars().count() <= max && (key != "title" || !s.is_empty()))
        {
            return Err(INVALID);
        }
    }
    production_visibility(body)?;
    if let Some(members) = body.get("membersIds").filter(|v| !v.is_null()) {
        ids(members)?;
    }
    if let Some(rules) = body.get("taskPermissions").filter(|v| !v.is_null()) {
        validate_permissions(rules, |_| true, |_| true, |_, _| true)?;
    }
    if body
        .get("attributesOwnerOnly")
        .is_some_and(|v| !v.is_boolean())
    {
        return Err(INVALID);
    }
    Ok(())
}

async fn save(
    app: &crate::http::App,
    user: i32,
    project: Option<i32>,
    body: Value,
) -> ApiResult<Value> {
    properties(&body)?;
    let mut tx = app.db.begin().await?;
    let (id, old_permissions) = if let Some(id) = project {
        let (owner,previous)=sqlx::query_as::<_,(i32,Option<Value>)>(r#"SELECT created_by_id,task_permissions FROM projects WHERE id=$1 AND "deletedAt" IS NULL FOR UPDATE"#)
            .bind(id).fetch_optional(&mut *tx).await?.ok_or(PROJECT_MISSING)?;
        if owner != user {
            crate::browse::access(&mut tx, id, user).await?;
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Недостаточно прав для изменения проекта",
            ));
        }
        (id, previous)
    } else {
        let prefix = body["prefix"]
            .as_str()
            .filter(|s| (3..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic()))
            .ok_or(INVALID)?
            .to_ascii_uppercase();
        let name = body["title"].as_str().ok_or(INVALID)?;
        let id=sqlx::query_scalar(r#"INSERT INTO projects(title,prefix,created_by_id,description,"createdAt","updatedAt") VALUES($1,$2,$3,'',now(),now()) ON CONFLICT(prefix) DO NOTHING RETURNING id"#)
            .bind(name).bind(prefix).bind(user).fetch_optional(&mut *tx).await?.ok_or(ApiError(StatusCode::CONFLICT,"Проект с таким префиксом уже существует"))?;
        (id, None)
    };
    let desired = if let Some(v) = body.get("membersIds").filter(|v| !v.is_null()) {
        let mut people = ids(v)?;
        if people.len() > 500 {
            return Err(INVALID);
        }
        if !people.contains(&user) {
            people.push(user);
        }
        Some(people)
    } else {
        project.is_none().then(|| vec![user])
    };
    let members: HashSet<i32> = if let Some(people) = &desired {
        people.iter().copied().collect()
    } else {
        let mut people=sqlx::query_scalar("SELECT m.user_id FROM project_members m JOIN users u ON u.id=m.user_id WHERE m.project_id=$1 AND u.ban=false").bind(id).fetch_all(&mut *tx).await?;
        people.push(user);
        people.into_iter().collect()
    };
    let chosen = body
        .get("productionInProgressColumnIds")
        .map(optional_ids)
        .transpose()?;
    references(
        &mut tx,
        id,
        &members,
        &body["taskPermissions"],
        chosen.as_deref().unwrap_or(&[]),
    )
    .await?;
    let permission = match body.get("taskPermissions") {
        Some(value) => Some(value.clone()),
        None if desired.is_some() => old_permissions.map(|mut value| {
            restrict(&mut value, &members);
            if let Some(boards) = value.get_mut("boards").and_then(Value::as_array_mut) {
                for board in boards {
                    restrict(board, &members)
                }
            }
            value
        }),
        _ => None,
    };
    let defs = body
        .get("taskAttributeDefinitions")
        .map(definitions)
        .transpose()?;
    sqlx::query(r#"UPDATE projects SET title=coalesce($2,title),description=CASE WHEN $3 THEN $4 ELSE description END,
        attributes_owner_only=coalesce($5,attributes_owner_only),show_in_production=coalesce($6,show_in_production),
        production_in_progress_column_ids=coalesce($7,production_in_progress_column_ids),task_attribute_definitions=coalesce($8,task_attribute_definitions),
        task_permissions=CASE WHEN $9 THEN nullif($10,'null'::jsonb) ELSE task_permissions END,"updatedAt"=now() WHERE id=$1"#)
        .bind(id).bind(body["title"].as_str()).bind(body.get("description").is_some()).bind(body["description"].as_str())
        .bind(body["attributesOwnerOnly"].as_bool()).bind(body["showInProduction"].as_bool()).bind(chosen).bind(defs)
        .bind(permission.is_some()).bind(permission).execute(&mut *tx).await?;
    if let Some(mut members) = desired {
        members.sort_unstable();
        let found = sqlx::query_scalar::<_, i32>(
            "SELECT id FROM users WHERE id=ANY($1) ORDER BY id FOR UPDATE",
        )
        .bind(&members)
        .fetch_all(&mut *tx)
        .await?;
        if found != members {
            return Err(ApiError(StatusCode::BAD_REQUEST, "Пользователь не найден"));
        }
        sqlx::query("DELETE FROM project_members WHERE project_id=$1 AND NOT(user_id=ANY($2))")
            .bind(id)
            .bind(&members)
            .execute(&mut *tx)
            .await?;
        sqlx::query(r#"INSERT INTO project_members(project_id,user_id,"order","createdAt","updatedAt")
            SELECT $1,u,coalesce((SELECT max("order")+1 FROM project_members WHERE user_id=u),0),now(),now()
            FROM unnest($2::int[]) u WHERE NOT EXISTS(SELECT FROM project_members WHERE project_id=$1 AND user_id=u)"#)
            .bind(id).bind(members).execute(&mut *tx).await?;
    }
    let result = sqlx::query_scalar(include_str!("projects.sql"))
        .bind(user)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    Ok(dates(result))
}

pub async fn create(
    State(app): Db,
    Extension(user): User,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    Ok((
        StatusCode::CREATED,
        Json(save(&app, user.id, None, body).await?),
    ))
}
pub async fn update(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    Ok(Json(save(&app, user.id, Some(id), body).await?))
}
