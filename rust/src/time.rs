use crate::{
    auth::Session,
    browse::{access, dates},
    http::{ApiError, ApiResult, App, Db, User},
};
use axum::{
    Extension, Json,
    extract::{Path, Query, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

pub async fn authorize(
    State(app): Db,
    Extension(user): User,
    req: Request,
    next: Next,
) -> Response {
    let mut required = vec![("general.time-tracking", "view")];
    if req.method() == Method::POST {
        required.push(("general.time-tracking", "create"));
    }
    if req.uri().path().ends_with("/tasks/time-report") {
        required.push(("general.projects", "view"));
    }
    let delegated = req.extensions().get::<crate::mcp::Delegated>().is_some();
    let permissions = match app.auth.permissions(&user, delegated).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    if !required.iter().all(|(resource, action)| {
        permissions
            .iter()
            .any(|(r, a)| r == resource && a == action)
    }) {
        return (StatusCode::FORBIDDEN,Json(json!({"statusCode":403,"message":{"code":"PERMISSION_DENIED","message":"Недостаточно прав для учёта времени",
            "requirementMode":"allOf","requiredPermissions":required.iter().map(|(r,a)|json!({"resource":r,"action":a})).collect::<Vec<_>>()}}))).into_response();
    }
    next.run(req).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    user_id: Option<i32>,
    duration_minutes: i32,
    comment: Option<String>,
}

async fn insert(
    app: &App,
    user: &Session,
    id: Option<i32>,
    body: Entry,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let target = body.user_id.unwrap_or(user.id);
    if target <= 0
        || !(1..=525600).contains(&body.duration_minutes)
        || body
            .comment
            .as_ref()
            .is_some_and(|s| s.chars().count() > 2000)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Некорректная запись времени",
        ));
    }
    let mut tx = app.db.begin().await?;
    if let Some(id) = id {
        let project=sqlx::query_scalar(r#"SELECT b.project_id FROM tasks t JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id
            WHERE t.id=$1 AND t."deletedAt" IS NULL AND c."deletedAt" IS NULL AND b."deletedAt" IS NULL FOR SHARE OF t,c,b"#)
            .bind(id).fetch_optional(&mut *tx).await?.ok_or(ApiError(StatusCode::NOT_FOUND,"Задача не найдена"))?;
        access(&mut tx, project, user.id).await?;
        if target != user.id {
            let member: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM projects p WHERE p.id=$1 AND (p.created_by_id=$2 OR
                EXISTS(SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=$2)))",
            )
            .bind(project)
            .bind(target)
            .fetch_one(&mut *tx)
            .await?;
            if !member {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Сотрудник не является участником проекта",
                ));
            }
        }
    }
    let enabled =
        sqlx::query_scalar::<_, bool>("SELECT ban IS NOT TRUE FROM users WHERE id=$1 FOR SHARE")
            .bind(target)
            .fetch_optional(&mut *tx)
            .await?;
    if enabled != Some(true) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Сотрудник не найден или заблокирован",
        ));
    }
    let row=sqlx::query_scalar(r#"WITH e AS (INSERT INTO task_time_entries(task_id,user_id,created_by_id,duration_minutes,comment)
        VALUES($1,$2,$3,$4,$5) RETURNING *) SELECT jsonb_build_object('id',e.id,'taskId',e.task_id,'userId',e.user_id,
        'createdById',e.created_by_id,'durationMinutes',e.duration_minutes,'comment',e.comment,'createdAt',e."createdAt",
        'actor',jsonb_build_object('id',u.id,'initial',u.initial,'login',u.login,'image',u.image)) FROM e JOIN users u ON u.id=e.user_id"#)
        .bind(id).bind(target).bind(user.id).bind(body.duration_minutes).bind(body.comment.as_deref().map(str::trim).filter(|s|!s.is_empty())).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(dates(row))))
}
pub async fn add_task(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(body): Json<Entry>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    insert(&app, &user, Some(id), body).await
}
pub async fn standalone(
    State(app): Db,
    Extension(user): User,
    Json(body): Json<Entry>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    insert(&app, &user, None, body).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Period {
    start: String,
    end: String,
    before_id: Option<i64>,
    limit: Option<i64>,
}

pub fn parse_date(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(value) = DateTime::parse_from_rfc3339(s) {
        return Some(value.to_utc());
    }
    if let Ok(value) = s.parse::<NaiveDateTime>() {
        return Some(value.and_utc());
    }
    s.parse::<NaiveDate>()
        .ok()?
        .and_hms_opt(0, 0, 0)
        .map(|v| v.and_utc())
}

async fn report(app: &App, user: i32, period: Period, standalone: bool) -> ApiResult<Json<Value>> {
    let invalid = ApiError(StatusCode::BAD_REQUEST, "Выберите период не более 32 дней");
    let (Some(start), Some(end)) = (parse_date(&period.start), parse_date(&period.end)) else {
        return Err(invalid);
    };
    let limit = period.limit.unwrap_or(500);
    if end <= start
        || end - start > chrono::Duration::days(32)
        || !(1..=500).contains(&limit)
        || period.before_id.is_some_and(|id| id <= 0)
    {
        return Err(invalid);
    }
    let mut rows: Vec<Value> = sqlx::query_scalar(include_str!("time_report.sql"))
        .bind(user)
        .bind(start.to_rfc3339())
        .bind(end.to_rfc3339())
        .bind(period.before_id)
        .bind(limit + 1)
        .bind(standalone)
        .fetch_all(&app.db)
        .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let cursor = if more {
        rows.last().map(|v| v["id"].clone())
    } else {
        None
    };
    Ok(Json(
        json!({"items":rows.into_iter().map(dates).collect::<Vec<_>>(),"nextCursor":cursor}),
    ))
}

pub async fn standalone_report(
    State(app): Db,
    Extension(user): User,
    Query(period): Query<Period>,
) -> ApiResult<Json<Value>> {
    report(&app, user.id, period, true).await
}
pub async fn task_report(
    State(app): Db,
    Extension(user): User,
    Query(period): Query<Period>,
) -> ApiResult<Json<Value>> {
    report(&app, user.id, period, false).await
}
