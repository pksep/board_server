use crate::{
    auth::Session,
    browse::{access, dates, snapshot},
    comments,
    filters::{Filters, INVALID},
    http::{ApiError, ApiResult, App, Db, User},
    tasks,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

type Params = Query<Vec<(String, String)>>;

pub async fn authorize(
    State(app): Db,
    Extension(user): User,
    req: Request,
    next: Next,
) -> Response {
    match app.auth.permissions(&user,false).await {
        Ok(grants) if grants.iter().any(|(r,a)| a=="view" && matches!(r.as_str(),"production.overview"|"production.tasks"))=>next.run(req).await,
        Ok(_)=>(StatusCode::FORBIDDEN,Json(json!({"statusCode":403,"message":{"code":"PERMISSION_DENIED","message":"Для просмотра загрузки нужно право просмотра производства или ПЗ","requirementMode":"anyOf","requiredPermissions":[{"resource":"production.overview","action":"view"},{"resource":"production.tasks","action":"view"}]}}))).into_response(),
        Err(e)=>e.into_response()
    }
}

pub async fn gantt(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Query(params): Params,
) -> ApiResult<Json<Value>> {
    let f = Filters(params);
    let mut db = snapshot(&app).await?;
    access(&mut db, id, user.id).await?;
    let mut result: Value = sqlx::query_scalar(include_str!("gantt.sql"))
        .bind(id)
        .bind(user.id)
        .bind(f.ids("assigneeIds", usize::MAX)?)
        .bind(f.flag("summaryOnly")?)
        .fetch_one(&mut *db)
        .await?;
    db.commit().await?;
    for item in result["items"].as_array_mut().unwrap() {
        *item = dates(item.take());
    }
    Ok(Json(result))
}
pub async fn workload(State(app): Db, Query(params): Params) -> ApiResult<Json<Vec<Value>>> {
    let f = Filters(params);
    let (start, end) = (
        f.date("start")?.ok_or(INVALID)?,
        f.date("end")?.ok_or(INVALID)?,
    );
    let debt = f.date("debtBefore")?;
    let ids = f.ids("erpUserIds", 250)?;
    if end <= start
        || end - start > chrono::Duration::days(31)
        || debt.is_some_and(|d| d > start)
        || (ids.is_empty()
            && f.0
                .iter()
                .any(|(k, _)| k.trim_end_matches("[]") == "erpUserIds"))
    {
        return Err(INVALID);
    }
    let rows = sqlx::query_scalar(include_str!("workload.sql"))
        .bind(ids)
        .bind(start.to_rfc3339())
        .bind(end.to_rfc3339())
        .bind(debt.map(|d| d.to_rfc3339()))
        .bind(f.flag("onlyProductionProjects")?)
        .fetch_all(&app.db)
        .await?;
    Ok(Json(rows.into_iter().map(dates).collect()))
}

async fn personal_data(
    app: &App,
    user: i32,
    f: &Filters,
    executor: Option<i32>,
    ids_only: bool,
) -> ApiResult<Value> {
    let limit = f.number("limit", 1, 100)?.unwrap_or(50);
    let offset = f.number("offset", 0, i32::MAX)?.unwrap_or(0);
    let mut cols = f.ids("columnIds", usize::MAX)?;
    if let Some(id) = f.number("columnId", 1, i32::MAX)?
        && cols.is_empty()
    {
        cols.push(id)
    }
    let mut statuses = f.list("columnStatuses");
    if let Some(s) = f.one("columnStatus")?
        && statuses.is_empty()
    {
        statuses.push(s.to_string())
    }
    for s in &mut statuses {
        if s == "in_review" {
            *s = "completed".into()
        }
        if !matches!(
            s.as_str(),
            "queued" | "in_progress" | "completed" | "archived"
        ) {
            return Err(INVALID);
        }
    }
    let mut result: Value = sqlx::query_scalar(include_str!("personal.sql"))
        .bind(user)
        .bind(executor.map(|e| e.to_string()))
        .bind(
            executor.is_some()
                || f.choice("scope", &["assigned", "created"], "created")? == "assigned",
        )
        .bind(cols)
        .bind(statuses)
        .bind(f.search()?)
        .bind(f.choice("sortBy", &["startDate", "dueDate"], "dueDate")? == "startDate")
        .bind(f.choice("sortDirection", &["asc", "desc"], "asc")? == "desc")
        .bind(i64::from(limit))
        .bind(i64::from(offset))
        .bind(f.flag("includeColumnOptions")? && offset == 0 && executor.is_none())
        .bind(ids_only)
        .fetch_one(&app.db)
        .await?;
    if !ids_only {
        let items = result["items"].as_array_mut().unwrap();
        for item in items.iter_mut() {
            item["task"] = tasks::card_dates(item["task"].take());
        }
        let next = i64::from(offset) + items.len() as i64;
        result["hasMore"] = json!(next < result["total"].as_i64().unwrap_or(0));
        result["offset"] = json!(next);
    }
    Ok(result)
}

async fn page(
    app: &App,
    user: &Session,
    headers: &HeaderMap,
    f: Filters,
    executor: Option<i32>,
) -> ApiResult<Json<Value>> {
    let mut result = personal_data(app, user.id, &f, executor, false).await?;
    let items = result["items"].as_array_mut().unwrap();
    let mut cards: Vec<_> = items.iter_mut().map(|item| item["task"].take()).collect();
    comments::attach(app, user, headers, &mut cards).await?;
    for (item, task) in items.iter_mut().zip(cards) {
        item["task"] = task;
    }
    Ok(Json(result))
}
pub async fn personal(
    State(app): Db,
    Extension(user): User,
    Query(params): Params,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    page(&app, &user, &headers, Filters(params), None).await
}
pub async fn executor(
    State(app): Db,
    Extension(user): User,
    Query(params): Params,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let mut f = Filters(params);
    let id = f.number("erpUserId", 1, i32::MAX)?.ok_or(INVALID)?;
    f.0.retain(|(k, _)| k == "limit" || k == "offset");
    page(&app, &user, &headers, f, Some(id)).await
}
pub async fn counts(
    State(app): Db,
    Extension(user): User,
    Query(params): Params,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let rows = personal_data(&app, user.id, &Filters(params), None, true).await?;
    let ids = serde_json::from_value(rows)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Invalid task IDs"))?;
    Ok(Json(
        comments::read(&app, &user, &headers, ids, false, false).await?,
    ))
}

pub async fn column(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Query(params): Params,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let f = Filters(params);
    let archive = f.choice("archive", &["active", "archived"], "active")? == "archived";
    let children = f.flag("includeSubtasks")?;
    let flat = archive || (children && f.flag("flatSubtasks")?);
    let limit = f.number("limit", 1, 100)?;
    let offset = f.number("offset", 0, i32::MAX)?.unwrap_or(0);
    let mut tx = snapshot(&app).await?;
    let (project,board_archived)=sqlx::query_as::<_,(i32,bool)>(r#"SELECT b.project_id,b."deletedAt" IS NOT NULL FROM board_columns c JOIN boards b ON b.id=c.board_id
        WHERE c.id=$1 AND c."deletedAt" IS NULL AND ($2 OR b."deletedAt" IS NULL)"#).bind(id).bind(archive).fetch_optional(&mut *tx).await?.ok_or(ApiError(StatusCode::NOT_FOUND,"Колонка не найдена"))?;
    access(&mut tx, project, user.id).await?;
    let search = f.search()?;
    let number = search
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|s| s.parse::<i32>().ok());
    let priorities = f.list("priorities");
    if priorities.len() > 4
        || priorities
            .iter()
            .any(|p| !matches!(p.as_str(), "low" | "medium" | "high" | "urgent"))
    {
        return Err(INVALID);
    }
    let (start_from, start_to, due_from, due_to) = (
        f.date("startDateFrom")?,
        f.date("startDateTo")?,
        f.date("dueDateFrom")?,
        f.date("dueDateTo")?,
    );
    if start_from.zip(start_to).is_some_and(|(a, b)| a > b)
        || due_from.zip(due_to).is_some_and(|(a, b)| a > b)
    {
        return Err(INVALID);
    }
    let (total, roots, ids) =
        sqlx::query_as::<_, (i64, i64, Vec<i32>)>(include_str!("column_tasks.sql"))
            .bind(id)
            .bind(archive)
            .bind(board_archived)
            .bind(flat)
            .bind(children)
            .bind(search)
            .bind(number)
            .bind(f.ids("assigneeIds", 100)?)
            .bind(f.ids("creatorIds", 100)?)
            .bind(priorities)
            .bind(f.ids("tagIds", 100)?)
            .bind(start_from.map(|d| d.to_rfc3339()))
            .bind(start_to.map(|d| d.to_rfc3339()))
            .bind(due_from.map(|d| d.to_rfc3339()))
            .bind(project)
            .bind(due_to.map(|d| d.to_rfc3339()))
            .bind(limit.map(i64::from))
            .bind(if limit.is_some() {
                i64::from(offset)
            } else {
                0
            })
            .fetch_one(&mut *tx)
            .await?;
    let mut items = tasks::cards(&mut tx, ids, archive, board_archived, project).await?;
    tx.commit().await?;
    comments::attach(&app, &user, &headers, &mut items).await?;
    let Some(limit) = limit else {
        return Ok(Json(json!(items)));
    };
    let mut result = json!({"hasMore":i64::from(offset)+ (items.len() as i64)<total,"items":items,"total":total,"offset":offset,"limit":limit});
    if flat {
        result["rootTotal"] = json!(roots)
    }
    Ok(Json(result))
}
