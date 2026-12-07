use crate::{
    browse::{access, dates},
    http::{ApiError, ApiResult, Db, User},
    planning,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Колонка не найдена");
const FIELDS: &str = r#"id,board_id AS "boardId",title,color,status,move_permission AS "movePermission","order","createdAt","updatedAt","deletedAt""#;

async fn board_access(db: &mut PgConnection, board: i32, user: i32) -> ApiResult<()> {
    let project = sqlx::query_scalar(
        r#"SELECT project_id FROM boards WHERE id=$1 AND "deletedAt" IS NULL FOR UPDATE"#,
    )
    .bind(board)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "Доска не найдена"))?;
    access(db, project, user).await?;
    Ok(())
}

pub(crate) async fn column_board(db: &mut PgConnection, id: i32, user: i32) -> ApiResult<i32> {
    let board = sqlx::query_scalar(
        r#"SELECT board_id FROM board_columns WHERE id=$1 AND "deletedAt" IS NULL"#,
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(MISSING)?;
    board_access(db, board, user).await?;
    Ok(board)
}

struct Fields<'a> {
    title: Option<&'a str>,
    color: Option<&'a str>,
    status: Option<&'a str>,
    permission: Option<&'a str>,
}

fn fields(body: &Value, create: bool) -> ApiResult<Fields<'_>> {
    let error = ApiError(StatusCode::BAD_REQUEST, "Некорректные параметры колонки");
    if !body.is_object() {
        return Err(error);
    }
    let string = |key: &str| body.get(key).and_then(Value::as_str);
    let title = string("title");
    if (create || body.get("title").is_some())
        && !title.is_some_and(|s| !s.is_empty() && s.chars().count() <= 255)
    {
        return Err(error);
    }
    let color = string("color");
    if body.get("color").is_some_and(|v| !v.is_null())
        && !color.is_some_and(|s| s.chars().count() <= 64)
    {
        return Err(error);
    }
    let status = match string("status") {
        Some("in_review") => Some("completed"),
        s => s,
    };
    if body.get("status").is_some_and(|v| !v.is_null())
        && !matches!(
            status,
            Some("queued" | "in_progress" | "completed" | "archived")
        )
    {
        return Err(error);
    }
    let permission = string("movePermission");
    if body.get("movePermission").is_some()
        && !matches!(permission, Some("any_actions" | "creators_only"))
    {
        return Err(error);
    }
    Ok(Fields {
        title,
        color,
        status,
        permission,
    })
}

pub async fn create(
    State(app): Db,
    Extension(user): User,
    Path(board): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let data = fields(&body, true)?;
    let mut tx = app.db.begin().await?;
    board_access(&mut tx, board, user.id).await?;
    let sql = format!(
        r#"WITH c AS (INSERT INTO board_columns(board_id,title,color,status,move_permission,"order","createdAt","updatedAt")
        SELECT $1,$2,$3,$4,$5,coalesce(max("order"),0)+1,now(),now() FROM board_columns WHERE board_id=$1 AND "deletedAt" IS NULL
        RETURNING {FIELDS}) SELECT to_jsonb(c) FROM c"#
    );
    let value = sqlx::query_scalar(&sql)
        .bind(board)
        .bind(data.title)
        .bind(data.color.filter(|s| !s.is_empty()))
        .bind(data.status)
        .bind(data.permission.unwrap_or("any_actions"))
        .fetch_one(&mut *tx)
        .await?;
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    let value = dates(value);
    app.realtime.board(board, "column:created", &value).await;
    Ok((StatusCode::CREATED, Json(value)))
}

pub async fn update(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let data = fields(&body, false)?;
    let mut tx = app.db.begin().await?;
    let board = column_board(&mut tx, id, user.id).await?;
    let sql = format!(
        r#"WITH c AS (UPDATE board_columns SET title=coalesce($2,title),color=CASE WHEN $3 THEN $4 ELSE color END,
        status=CASE WHEN $5 THEN $6 ELSE status END,move_permission=coalesce($7,move_permission),"updatedAt"=now()
        WHERE id=$1 AND "deletedAt" IS NULL RETURNING {FIELDS}) SELECT to_jsonb(c) FROM c"#
    );
    let value = sqlx::query_scalar(&sql)
        .bind(id)
        .bind(data.title)
        .bind(body.get("color").is_some())
        .bind(data.color)
        .bind(body.get("status").is_some())
        .bind(data.status)
        .bind(data.permission)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(MISSING)?;
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    let value = dates(value);
    app.realtime.board(board, "column:updated", &value).await;
    Ok(Json(value))
}

pub async fn delete(State(app): Db, Extension(user): User, Path(id): Path<i32>) -> ApiResult<()> {
    let mut tx = app.db.begin().await?;
    let board = column_board(&mut tx, id, user.id).await?;
    let result=sqlx::query(r#"UPDATE board_columns SET "deletedAt"=now(),"updatedAt"=now() WHERE id=$1 AND "deletedAt" IS NULL"#).bind(id).execute(&mut *tx).await?;
    if result.rows_affected() == 0 {
        return Err(MISSING);
    }
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    app.realtime
        .board(board, "column:deleted", &json!({"id":id}))
        .await;
    Ok(())
}

#[derive(Deserialize)]
pub struct Reorder {
    pub ids: Vec<i32>,
}

impl Reorder {
    pub fn validate(&self) -> ApiResult<()> {
        let mut unique = std::collections::HashSet::new();
        if self.ids.len() > 1000 || self.ids.iter().any(|&i| i < 1 || !unique.insert(i)) {
            return Err(ApiError(StatusCode::BAD_REQUEST, "Некорректный порядок"));
        }
        Ok(())
    }
}

pub async fn reorder(
    State(app): Db,
    Extension(user): User,
    Path(board): Path<i32>,
    Json(body): Json<Reorder>,
) -> ApiResult<()> {
    body.validate()?;
    reorder_columns(&app.db, board, user.id, &body.ids, async |ids| {
        app.realtime
            .board(board, "column:reordered", &json!({"ids":ids}))
            .await
    })
    .await
}

async fn reorder_columns(
    pool: &sqlx::PgPool,
    board: i32,
    user: i32,
    ids: &[i32],
    notify: impl AsyncFnOnce(&[i32]),
) -> ApiResult<()> {
    let mut tx = pool.begin().await?;
    board_access(&mut tx, board, user).await?;
    if !ids.is_empty() {
        sqlx::query(r#"UPDATE board_columns c SET "order"=v.position,"updatedAt"=now()
            FROM (SELECT id,max(position)::int-1 AS position FROM unnest($1::int[]) WITH ORDINALITY AS pairs(id,position) GROUP BY id) v
            WHERE c.id=v.id AND c.board_id=$2 AND c."deletedAt" IS NULL"#).bind(ids).bind(board).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    notify(ids).await;
    Ok(())
}

#[cfg(test)]
mod reference;
