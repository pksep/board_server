use crate::http::{ApiError, ApiResult, App, Db, User};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};

pub const PROJECT_MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Проект не найден");
const BOARD_MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Доска не найдена");
const PROJECTS: &str = include_str!("projects.sql");
const COLUMNS: &str = include_str!("columns.sql");

const PROJECT_ACCESS: &str = r#"SELECT created_by_id=$2 FROM projects p WHERE id=$1 AND "deletedAt" IS NULL
    AND (created_by_id=$2 OR EXISTS(SELECT FROM project_members WHERE project_id=p.id AND user_id=$2))"#;

async fn project_access(db: &mut PgConnection, id: i32, user: i32, query: &str) -> ApiResult<bool> {
    sqlx::query_scalar(query)
        .bind(id)
        .bind(user)
        .fetch_optional(db)
        .await?
        .ok_or(PROJECT_MISSING)
}

pub async fn access(db: &mut PgConnection, id: i32, user: i32) -> ApiResult<bool> {
    project_access(db, id, user, &format!("{PROJECT_ACCESS} FOR SHARE OF p")).await
}

pub async fn read_access(db: &mut PgConnection, id: i32, user: i32) -> ApiResult<bool> {
    project_access(db, id, user, PROJECT_ACCESS).await
}

pub async fn snapshot(app: &App) -> ApiResult<Transaction<'_, Postgres>> {
    Ok(app
        .db
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?)
}

// PostgreSQL returns an offset and up to six fractional digits. The browser contract uses JS Date ISO format.
pub fn dates(mut object: Value) -> Value {
    for key in [
        "createdAt",
        "updatedAt",
        "deletedAt",
        "startDate",
        "endDate",
        "dueDate",
        "readAt",
        "productionStartDate",
    ] {
        if let Some(value) = object.get_mut(key)
            && let Some(date) = value
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        {
            *value = json!(
                date.to_utc()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            );
        }
    }
    object
}

pub async fn projects(State(app): Db, Extension(user): User) -> ApiResult<Json<Vec<Value>>> {
    let rows = sqlx::query_scalar::<_, Value>(PROJECTS)
        .bind(user.id)
        .bind(None::<i32>)
        .fetch_all(&app.db)
        .await?;
    Ok(Json(rows.into_iter().map(dates).collect()))
}

pub async fn project(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<Json<Value>> {
    let row = sqlx::query_scalar(PROJECTS)
        .bind(user.id)
        .bind(id)
        .fetch_optional(&app.db)
        .await?
        .ok_or(PROJECT_MISSING)?;
    Ok(Json(dates(row)))
}

pub async fn prefix(State(app): Db, Path(prefix): Path<String>) -> ApiResult<Json<Value>> {
    let available = sqlx::query_scalar::<_, bool>(
        r#"SELECT NOT EXISTS(SELECT FROM projects WHERE prefix=$1 AND "deletedAt" IS NULL)"#,
    )
    .bind(prefix.to_uppercase())
    .fetch_one(&app.db)
    .await?;
    Ok(Json(json!({"available":available})))
}

pub async fn delete_project(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<()> {
    let mut tx = app.db.begin().await?;
    if !access(&mut tx, id, user.id).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Недостаточно прав для изменения проекта",
        ));
    }
    sqlx::query(r#"UPDATE projects SET "deletedAt"=now(),"updatedAt"=now() WHERE id=$1"#)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    crate::planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn favorite(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<Json<Value>> {
    let mut tx = app.db.begin().await?;
    access(&mut tx, id, user.id).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1,$2)")
        .bind(id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    let removed = sqlx::query("DELETE FROM user_favorites WHERE project_id=$1 AND user_id=$2")
        .bind(id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    let added = removed.rows_affected() == 0;
    if added {
        sqlx::query(r#"INSERT INTO user_favorites(project_id,user_id,"createdAt","updatedAt") VALUES($1,$2,now(),now())"#)
            .bind(id).bind(user.id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"isFavorite":added})))
}

#[derive(Deserialize)]
pub struct Order {
    ids: Vec<i32>,
}

pub async fn reorder(
    State(app): Db,
    Extension(user): User,
    Json(body): Json<Order>,
) -> ApiResult<()> {
    let invalid = ApiError(
        StatusCode::BAD_REQUEST,
        "Порядок должен содержать все доступные проекты без повторов",
    );
    if body.ids.len() > 500 || body.ids.iter().any(|id| *id <= 0) {
        return Err(invalid);
    }
    let mut tx = app.db.begin().await?;
    let existing = sqlx::query_scalar::<_, i32>(
        r#"SELECT m.project_id FROM project_members m JOIN projects p ON p.id=m.project_id
        WHERE m.user_id=$1 AND p."deletedAt" IS NULL ORDER BY m.project_id FOR UPDATE OF m"#,
    )
    .bind(user.id)
    .fetch_all(&mut *tx)
    .await?;
    let mut sorted = body.ids.clone();
    sorted.sort_unstable();
    if existing != sorted || sorted.windows(2).any(|w| w[0] == w[1]) {
        return Err(invalid);
    }
    sqlx::query(r#"UPDATE project_members m SET "order"=v.position::int-1,"updatedAt"=now()
        FROM unnest($1::int[]) WITH ORDINALITY v(id,position) WHERE m.project_id=v.id AND m.user_id=$2"#)
        .bind(body.ids).bind(user.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardsQuery {
    archive: Option<String>,
    include_column_titles: Option<bool>,
    limit: Option<i64>,
    offset: Option<i64>,
}

pub async fn boards(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Query(query): Query<BoardsQuery>,
) -> ApiResult<Json<Value>> {
    let archived = match query.archive.as_deref() {
        Some("archived") => true,
        None | Some("active") => false,
        _ => return Err(ApiError(StatusCode::BAD_REQUEST, "Invalid archive filter")),
    };
    if query.limit.is_some_and(|v| !(1..=100).contains(&v)) || query.offset.is_some_and(|v| v < 0) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Invalid pagination"));
    }
    let mut tx = snapshot(&app).await?;
    read_access(&mut tx, id, user.id).await?;
    let offset = if query.limit.is_some() {
        query.offset.unwrap_or(0)
    } else {
        0
    };
    let (items, total): (Value, i64) = sqlx::query_as(include_str!("boards.sql"))
        .bind(id)
        .bind(archived)
        .bind(query.include_column_titles.unwrap_or(false))
        .bind(query.limit)
        .bind(offset)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let items: Vec<_> = serde_json::from_value::<Vec<Value>>(items)
        .expect("jsonb_agg returns an array")
        .into_iter()
        .map(dates)
        .collect();
    Ok(Json(if let Some(limit) = query.limit {
        json!({"items":items,"total":total,"limit":limit,"offset":offset,"hasMore":!items.is_empty() && (items.len() as i64)<total-offset})
    } else {
        json!(items)
    }))
}

async fn accessible_board(
    db: &mut PgConnection,
    id: i32,
    user: i32,
    archive: bool,
) -> ApiResult<Value> {
    let row:Option<(i32,Value)>=sqlx::query_as(r#"SELECT project_id,jsonb_build_object('id',id,'projectId',project_id,
        'title',title,'membersIds',members_ids,'startDate',start_date,'endDate',end_date,'order',"order",
        'createdAt',"createdAt",'updatedAt',"updatedAt",'deletedAt',"deletedAt") FROM boards WHERE id=$1 AND ($2 OR "deletedAt" IS NULL)"#)
        .bind(id).bind(archive).fetch_optional(&mut *db).await?;
    let (project, board) = row.ok_or(BOARD_MISSING)?;
    read_access(db, project, user).await?;
    Ok(dates(board))
}

pub(crate) async fn board_columns(db: &mut PgConnection, id: i32) -> ApiResult<Vec<Value>> {
    let rows = sqlx::query_scalar(COLUMNS).bind(id).fetch_all(db).await?;
    Ok(rows.into_iter().map(dates).collect())
}

/// Only send column metadata. Cards, filters and paging use the existing archive list for each column.
pub async fn archived_task_columns(
    State(app): Db,
    Extension(user): User,
    Path(project): Path<i32>,
) -> ApiResult<Json<Vec<Value>>> {
    let mut tx = snapshot(&app).await?;
    read_access(&mut tx, project, user.id).await?;
    let columns = sqlx::query_scalar(
        r#"SELECT jsonb_build_object('id',c.id,'title',c.title,'boardId',b.id,'boardTitle',b.title,
                    'boardArchived',b."deletedAt" IS NOT NULL,'color',c.color,'status',c.status,'order',c."order")
           FROM boards b JOIN board_columns c ON c.board_id=b.id AND c."deletedAt" IS NULL
           WHERE b.project_id=$1 AND EXISTS (SELECT FROM tasks t WHERE t.column_id=c.id
               AND (t."deletedAt" IS NOT NULL OR b."deletedAt" IS NOT NULL))
           ORDER BY b."order",b.id,c."order",c.id"#,
    )
    .bind(project)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(columns))
}

pub async fn board(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<Json<Value>> {
    let mut tx = snapshot(&app).await?;
    let mut board = accessible_board(&mut tx, id, user.id, true).await?;
    board["columns"] = json!(board_columns(&mut tx, id).await?);
    tx.commit().await?;
    Ok(Json(board))
}

pub async fn columns(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<Json<Vec<Value>>> {
    let mut tx = snapshot(&app).await?;
    accessible_board(&mut tx, id, user.id, false).await?;
    let columns = board_columns(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(columns))
}
