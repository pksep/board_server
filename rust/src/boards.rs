use crate::{
    browse::{access, dates},
    columns::Reorder,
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

const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Доска не найдена");
const FIELDS: &str = r#"id,title,project_id AS "projectId",members_ids AS "membersIds",start_date AS "startDate",end_date AS "endDate","order","createdAt","updatedAt","deletedAt""#;

fn date(body: &Value, key: &str) -> ApiResult<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => crate::time::parse_date(s)
            .map(|d| Some(d.to_rfc3339()))
            .ok_or(ApiError(StatusCode::BAD_REQUEST, "Некорректная дата")),
        _ => Err(ApiError(StatusCode::BAD_REQUEST, "Некорректная дата")),
    }
}

struct CreateBoardInput<'a> {
    title: &'a str,
    start_date: Option<&'a str>,
    end_date: Option<&'a str>,
}

impl<'a> CreateBoardInput<'a> {
    fn parse(body: &'a Value) -> ApiResult<Self> {
        let title = crate::validation::title(body, true, false)?.expect("required board title");
        date(body, "startDate")?;
        date(body, "endDate")?;
        Ok(Self {
            title,
            start_date: body["startDate"].as_str(),
            end_date: body["endDate"].as_str(),
        })
    }
}

#[cfg(test)]
mod reference;

async fn members(
    db: &mut PgConnection,
    project: i32,
    specified: Option<&Value>,
) -> ApiResult<Value> {
    let active = sqlx::query_scalar::<_, i32>(
        "SELECT m.user_id FROM project_members m JOIN users u ON u.id=m.user_id
        WHERE m.project_id=$1 AND u.ban=false ORDER BY m.user_id FOR SHARE OF u,m",
    )
    .bind(project)
    .fetch_all(db)
    .await?;
    if let Some(ids) = crate::validation::board_members(specified)? {
        if ids.iter().any(|id| !active.contains(id)) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Участниками доски могут быть только действующие участники проекта",
            ));
        }
        return Ok(json!(ids));
    }
    Ok(json!(active))
}

async fn locked_board(
    db: &mut PgConnection,
    id: i32,
    user: i32,
    archived: bool,
) -> ApiResult<(i32, bool)> {
    let (project,deleted)=sqlx::query_as(r#"SELECT project_id,"deletedAt" IS NOT NULL FROM boards WHERE id=$1 AND ($2 OR "deletedAt" IS NULL) FOR UPDATE"#)
        .bind(id).bind(archived).fetch_optional(&mut *db).await?.ok_or(MISSING)?;
    access(db, project, user).await?;
    Ok((project, deleted))
}

async fn result(db: &mut PgConnection, id: i32) -> ApiResult<Value> {
    let sql = format!("SELECT to_jsonb(b) FROM (SELECT {FIELDS} FROM boards WHERE id=$1) b");
    Ok(dates(
        sqlx::query_scalar(&sql).bind(id).fetch_one(db).await?,
    ))
}

pub async fn create(
    State(app): Db,
    Extension(user): User,
    Path(project): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let CreateBoardInput {
        title: name,
        start_date: start,
        end_date: end,
    } = CreateBoardInput::parse(&body)?;
    let mut tx = app.db.begin().await?;
    access(&mut tx, project, user.id).await?;
    // Serialize appends to this project's board order without blocking readers.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('board-order:' || $1,0))")
        .bind(project.to_string())
        .execute(&mut *tx)
        .await?;
    let members = members(&mut tx, project, body.get("membersIds")).await?;
    let source = if let Some(v) = body.get("sourceBoardId").filter(|v| !v.is_null()) {
        let source = v
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .filter(|v| *v > 0)
            .ok_or(ApiError(
                StatusCode::BAD_REQUEST,
                "Некорректная исходная доска",
            ))?;
        let exists:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT FROM boards WHERE id=$1 AND project_id=$2 AND "deletedAt" IS NULL)"#).bind(source).bind(project).fetch_one(&mut *tx).await?;
        if !exists {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Исходная доска не принадлежит проекту",
            ));
        }
        Some(source)
    } else {
        None
    };
    let id=sqlx::query_scalar(r#"INSERT INTO boards(project_id,title,start_date,end_date,members_ids,"order","createdAt","updatedAt")
        SELECT $1,$2,$3::text::timestamptz,$4::text::timestamptz,$5,coalesce(max("order"),0)+1,now(),now()
        FROM boards WHERE project_id=$1 AND "deletedAt" IS NULL RETURNING id"#)
        .bind(project).bind(name).bind(start).bind(end).bind(members).fetch_one(&mut *tx).await?;
    if let Some(source) = source {
        sqlx::query(r#"INSERT INTO board_columns(board_id,title,color,status,move_permission,"order","createdAt","updatedAt")
            SELECT $1,title,color,status,coalesce(move_permission,'any_actions'),"order",now(),now()
            FROM board_columns WHERE board_id=$2 AND "deletedAt" IS NULL ORDER BY "order",id"#)
            .bind(id).bind(source).execute(&mut *tx).await?;
    }
    let value = result(&mut tx, id).await?;
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(value)))
}

pub async fn update(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let (project, _) = locked_board(&mut tx, id, user.id, false).await?;
    let selected = if body.get("membersIds").is_some() {
        Some(members(&mut tx, project, body.get("membersIds")).await?)
    } else {
        None
    };
    sqlx::query(r#"UPDATE boards SET title=coalesce($2,title),members_ids=coalesce($3,members_ids),
        start_date=CASE WHEN $4 THEN $5::text::timestamptz ELSE start_date END,
        end_date=CASE WHEN $6 THEN $7::text::timestamptz ELSE end_date END,"updatedAt"=now() WHERE id=$1"#)
        .bind(id).bind(crate::validation::title(&body,false,false)?).bind(selected).bind(body.get("startDate").is_some()).bind(date(&body,"startDate")?)
        .bind(body.get("endDate").is_some()).bind(date(&body,"endDate")?).execute(&mut *tx).await?;
    let value = result(&mut tx, id).await?;
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    Ok(Json(value))
}

pub async fn reorder(
    State(app): Db,
    Extension(user): User,
    Path(project): Path<i32>,
    Json(body): Json<Reorder>,
) -> ApiResult<()> {
    body.validate()?;
    let mut tx = app.db.begin().await?;
    access(&mut tx, project, user.id).await?;
    sqlx::query(r#"UPDATE boards b SET "order"=v.n::int-1,"updatedAt"=now() FROM unnest($1::int[]) WITH ORDINALITY v(id,n)
        WHERE b.id=v.id AND b.project_id=$2 AND b."deletedAt" IS NULL"#).bind(&body.ids).bind(project).execute(&mut *tx).await?;
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    app.realtime
        .project(project, "board:reordered", &json!({"ids":body.ids}))
        .await;
    Ok(())
}

async fn archive(app: &crate::http::App, user: i32, id: i32, restore: bool) -> ApiResult<Value> {
    let mut tx = app.db.begin().await?;
    let (_, deleted) = locked_board(&mut tx, id, user, restore).await?;
    if deleted == restore {
        sqlx::query(r#"UPDATE boards SET "deletedAt"=CASE WHEN $2 THEN NULL ELSE now() END,"updatedAt"=now() WHERE id=$1"#)
            .bind(id).bind(restore).execute(&mut *tx).await?;
        sqlx::query(r#"UPDATE tasks t SET "deletedAt"=CASE WHEN $2 THEN NULL ELSE now() END FROM board_columns c
            WHERE c.board_id=$1 AND c."deletedAt" IS NULL AND t.column_id=c.id AND (t."deletedAt" IS NOT NULL)=$2"#)
            .bind(id).bind(restore).execute(&mut *tx).await?;
        planning::invalidate(&mut tx).await?;
    }
    let value = result(&mut tx, id).await?;
    tx.commit().await?;
    Ok(value)
}
pub async fn delete(State(app): Db, Extension(user): User, Path(id): Path<i32>) -> ApiResult<()> {
    archive(&app, user.id, id, false).await.map_err(|error| {
        if error.0 == StatusCode::INTERNAL_SERVER_ERROR {
            ApiError(error.0, "Ошибка при удалении доски")
        } else {
            error
        }
    })?;
    Ok(())
}
pub async fn restore(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    Ok((
        StatusCode::CREATED,
        Json(archive(&app, user.id, id, true).await?),
    ))
}
