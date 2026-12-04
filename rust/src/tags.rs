use crate::{
    browse::{access, dates},
    http::{ApiError, ApiResult, Db, User},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::Value;

const FIELDS: &str =
    r#"id, project_id AS "projectId", label,color,description,"createdAt","updatedAt","deletedAt""#;
const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Тег не найден");

pub async fn list(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<Json<Vec<Value>>> {
    let mut tx = app.db.begin().await?;
    access(&mut tx, id, user.id).await?;
    let query = format!(
        r#"SELECT to_jsonb(t) FROM (SELECT {FIELDS} FROM project_tags WHERE project_id=$1 AND "deletedAt" IS NULL ORDER BY label,id) t"#
    );
    let tags = sqlx::query_scalar(&query)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(tags.into_iter().map(dates).collect()))
}

fn field<'a>(body: &'a Value, key: &str, required: bool, max: usize) -> ApiResult<Option<&'a str>> {
    match body.get(key) {
        Some(Value::String(s))
            if (key == "description" || !s.is_empty()) && s.chars().count() <= max =>
        {
            Ok(Some(s))
        }
        None if !required => Ok(None),
        Some(Value::Null) if key == "description" => Ok(None),
        _ => Err(ApiError(StatusCode::BAD_REQUEST, "Некорректные поля тега")),
    }
}

pub async fn create(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let mut tx = app.db.begin().await?;
    access(&mut tx, id, user.id).await?;
    let query = format!(
        r#"WITH t AS (INSERT INTO project_tags(project_id,label,color,description,"createdAt","updatedAt")
        VALUES($1,$2,$3,$4,now(),now()) RETURNING {FIELDS}) SELECT to_jsonb(t) FROM t"#
    );
    let tag = sqlx::query_scalar(&query)
        .bind(id)
        .bind(field(&body, "label", true, 255)?)
        .bind(field(&body, "color", true, 64)?)
        .bind(field(&body, "description", false, 10000)?.unwrap_or(""))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(dates(tag))))
}

async fn tag_access(db: &mut sqlx::PgConnection, id: i32, user: i32) -> ApiResult<()> {
    let project = sqlx::query_scalar(
        r#"SELECT project_id FROM project_tags WHERE id=$1 AND "deletedAt" IS NULL FOR UPDATE"#,
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(MISSING)?;
    access(db, project, user).await?;
    Ok(())
}

pub async fn update(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    if !body.is_object() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Некорректные поля тега"));
    }
    let mut tx = app.db.begin().await?;
    tag_access(&mut tx, id, user.id).await?;
    let query = format!(
        r#"WITH t AS (UPDATE project_tags SET label=coalesce($2,label),color=coalesce($3,color),
        description=CASE WHEN $5 THEN $4 ELSE description END, "updatedAt"=CASE WHEN (label,color,description) IS DISTINCT FROM
        (coalesce($2,label),coalesce($3,color),CASE WHEN $5 THEN $4 ELSE description END) THEN now() ELSE "updatedAt" END
        WHERE id=$1 RETURNING {FIELDS}) SELECT to_jsonb(t) FROM t"#
    );
    let tag = sqlx::query_scalar(&query)
        .bind(id)
        .bind(field(&body, "label", false, 255)?)
        .bind(field(&body, "color", false, 64)?)
        .bind(field(&body, "description", false, 10000)?)
        .bind(body.get("description").is_some())
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(dates(tag)))
}

pub async fn remove(State(app): Db, Extension(user): User, Path(id): Path<i32>) -> ApiResult<()> {
    let mut tx = app.db.begin().await?;
    tag_access(&mut tx, id, user.id).await?;
    sqlx::query("DELETE FROM task_tags WHERE project_tag_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"UPDATE project_tags SET "deletedAt"=now(),"updatedAt"=now() WHERE id=$1"#)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
