use crate::{
    browse::{dates, read_access, snapshot},
    http::{ApiError, ApiResult, Db, User},
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

struct Location {
    project: i32,
    archived: bool,
    board_archived: bool,
    column: Value,
}

async fn location(db: &mut PgConnection, id: i32, user: i32) -> ApiResult<Location> {
    let (project,archived,board_archived,column)=sqlx::query_as::<_,(i32,bool,bool,Option<Value>)>(r#"
        SELECT b.project_id,t."deletedAt" IS NOT NULL,b."deletedAt" IS NOT NULL,
        CASE WHEN c."deletedAt" IS NULL THEN jsonb_build_object('id',c.id,'boardId',b.id) END
        FROM tasks t JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id WHERE t.id=$1"#)
        .bind(id).fetch_optional(&mut *db).await?.ok_or(ApiError(StatusCode::NOT_FOUND,"Задача не найдена"))?;
    read_access(db, project, user).await?;
    Ok(Location {
        project,
        archived,
        board_archived,
        column: column.unwrap_or(Value::Null),
    })
}

pub async fn check_access(db: &mut PgConnection, id: i32, user: i32) -> ApiResult<()> {
    location(db, id, user).await?;
    Ok(())
}

pub(crate) fn card_dates(mut card: Value) -> Value {
    for key in ["assignees", "tags", "subtasks"] {
        if let Some(rows) = card.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows {
                let value = row.take();
                *row = if key == "subtasks" {
                    card_dates(value)
                } else {
                    dates(value)
                };
            }
        }
    }
    dates(card)
}

pub(crate) async fn cards(
    db: &mut PgConnection,
    ids: Vec<i32>,
    archived: bool,
    board_archived: bool,
    project: i32,
) -> ApiResult<Vec<Value>> {
    let mut result: Vec<Value> = Vec::with_capacity(ids.len());
    let mut rows =
        sqlx::query_as::<_, (bool, Option<String>, Value)>(include_str!("task_cards.sql"))
            .bind(ids)
            .bind(archived)
            .bind(board_archived)
            .bind(project)
            .fetch(db);
    // The query returns each root immediately followed by its ordered children.
    while let Some((root, description, card)) = rows.try_next().await? {
        let mut card = card_dates(card);
        card["description"] = description.into();
        if root {
            card["subtasks"] = Value::Array(Vec::new());
            result.push(card);
        } else {
            let parent = result.last_mut().expect("a child follows its root card");
            parent["subtasks"]
                .as_array_mut()
                .expect("root subtask list")
                .push(card);
        }
    }
    Ok(result)
}

pub async fn task(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    headers: axum::http::HeaderMap,
) -> ApiResult<Json<Value>> {
    let mut tx = snapshot(&app).await?;
    let loc = location(&mut tx, id, user.id).await?;
    let mut card = cards(
        &mut tx,
        vec![id],
        loc.archived,
        loc.board_archived,
        loc.project,
    )
    .await?
    .pop()
    .ok_or(ApiError(StatusCode::NOT_FOUND, "Задача не найдена"))?;
    card["column"] = loc.column;
    tx.commit().await?;
    crate::comments::attach(&app, &user, &headers, std::slice::from_mut(&mut card)).await?;
    Ok(Json(card))
}

/// Resolve a displayed number in the caller's active projects, including subtasks.
/// A bare number may match several projects. Never use it as the primary key.
pub(crate) async fn by_number(
    db: &sqlx::PgPool,
    user: i32,
    number: i32,
    prefix: Option<&str>,
) -> ApiResult<Value> {
    const LIMIT: usize = 20;
    let mut items = sqlx::query_scalar::<_, Value>(include_str!("tasks_by_number.sql"))
        .bind(user)
        .bind(number)
        .bind(prefix.map(str::to_ascii_uppercase))
        .bind((LIMIT + 1) as i32)
        .fetch_all(db)
        .await?;
    let more = items.len() > LIMIT;
    items.truncate(LIMIT);
    Ok(json!({"items":items,"hasMore":more}))
}

pub async fn board_tasks(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    headers: axum::http::HeaderMap,
) -> ApiResult<Json<Vec<Value>>> {
    let mut tx = snapshot(&app).await?;
    let project =
        sqlx::query_scalar(r#"SELECT project_id FROM boards WHERE id=$1 AND "deletedAt" IS NULL"#)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(ApiError(StatusCode::NOT_FOUND, "Доска не найдена"))?;
    read_access(&mut tx, project, user.id).await?;
    let ids=sqlx::query_scalar(r#"SELECT t.id FROM tasks t JOIN board_columns c ON c.id=t.column_id WHERE c.board_id=$1 AND c."deletedAt" IS NULL
        AND t."deletedAt" IS NULL AND t.parent_task_id IS NULL ORDER BY t."order",t.id"#).bind(id).fetch_all(&mut *tx).await?;
    let mut result = cards(&mut tx, ids, false, false, project).await?;
    tx.commit().await?;
    crate::comments::attach(&app, &user, &headers, &mut result).await?;
    Ok(Json(result))
}

pub async fn subtasks(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    headers: axum::http::HeaderMap,
) -> ApiResult<Json<Vec<Value>>> {
    let mut tx = snapshot(&app).await?;
    let loc = location(&mut tx, id, user.id).await?;
    let ids=sqlx::query_scalar(r#"SELECT t.id FROM tasks t JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id
        WHERE parent_task_id=$1 AND b.project_id=$4 AND ($3 OR (t."deletedAt" IS NOT NULL)=$2) ORDER BY t."createdAt",t.id"#)
        .bind(id).bind(loc.archived).bind(loc.board_archived).bind(loc.project).fetch_all(&mut *tx).await?;
    let mut result = cards(&mut tx, ids, loc.archived, loc.board_archived, loc.project).await?;
    tx.commit().await?;
    crate::comments::attach(&app, &user, &headers, &mut result).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    limit: Option<i64>,
    before_id: Option<i64>,
}

impl Page {
    fn size(&self) -> ApiResult<i64> {
        let size = self.limit.unwrap_or(50);
        if !(1..=100).contains(&size) || self.before_id.is_some_and(|id| id < 1) {
            return Err(ApiError(StatusCode::BAD_REQUEST, "Invalid pagination"));
        }
        Ok(size)
    }
    fn format(&self, mut items: Vec<Value>, size: i64) -> Value {
        let has_next = items.len() > size as usize;
        items.truncate(size as usize);
        let cursor = if has_next {
            items.last().map(|v| v["id"].clone())
        } else {
            None
        };
        json!({"items":items.into_iter().map(dates).collect::<Vec<_>>(),"nextCursor":cursor})
    }
}

pub async fn history(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Query(page): Query<Page>,
) -> ApiResult<Json<Value>> {
    let mut tx = snapshot(&app).await?;
    let loc = location(&mut tx, id, user.id).await?;
    let size = page.size()?;
    let rows=sqlx::query_scalar(r#"SELECT jsonb_build_object('id',e.id,'projectId',project_id,'entityType',entity_type,'entityId',entity_id,
        'actionType',action_type,'actorUserId',actor_user_id,'changes',changes,'metadata',metadata,'createdAt',e."createdAt",
        'actor',CASE WHEN u.id IS NOT NULL THEN jsonb_build_object('id',u.id,'login',u.login,'initial',u.initial,'image',u.image) END)
        FROM activity_events e LEFT JOIN users u ON u.id=e.actor_user_id WHERE e.project_id=$1 AND entity_type='task' AND entity_id=$2
        AND ($3::bigint IS NULL OR e.id<$3) ORDER BY e.id DESC LIMIT $4"#).bind(loc.project).bind(id.to_string()).bind(page.before_id).bind(size+1).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(page.format(rows, size)))
}

pub async fn time_entries(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Query(page): Query<Page>,
) -> ApiResult<Json<Value>> {
    let mut tx = snapshot(&app).await?;
    location(&mut tx, id, user.id).await?;
    let size = page.size()?;
    let total = sqlx::query_scalar::<_, i64>(
        "SELECT coalesce(sum(duration_minutes),0)::bigint FROM task_time_entries WHERE task_id=$1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let rows=sqlx::query_scalar(r#"SELECT jsonb_build_object('id',e.id,'taskId',task_id,'userId',user_id,'createdById',created_by_id,
        'durationMinutes',duration_minutes,'comment',comment,'createdAt',e."createdAt",'actor',jsonb_build_object('id',u.id,'login',u.login,'initial',u.initial,'image',u.image))
        FROM task_time_entries e JOIN users u ON u.id=e.user_id WHERE task_id=$1 AND ($2::bigint IS NULL OR e.id<$2) ORDER BY e.id DESC LIMIT $3"#)
        .bind(id).bind(page.before_id).bind(size+1).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let mut result = page.format(rows, size);
    result["totalMinutes"] = json!(total);
    Ok(Json(result))
}
