use crate::{
    auth::Session,
    browse::{dates, read_access, snapshot},
    comments,
    filters::{Filters, INVALID},
    http::{ApiError, ApiResult, App, Db, User},
    tasks,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};

type Params = Query<Vec<(String, String)>>;

// All projections and access rules live in the same SQL. Known filter values let
// PostgreSQL reuse a plan for the two default lists without replanning optional joins.
macro_rules! personal_query {
    ($($values:literal),+) => {
        concat!(
            "WITH input(viewer,executor,assigned,column_ids,statuses,search_term,sort_by,descending,",
            "page_limit,page_offset,with_options,ids_only,project_ids,assignee_ids) AS NOT MATERIALIZED (VALUES (",
            $($values),+, ")),\n", include_str!("personal.sql")
        )
    }
}

macro_rules! default_list {
    ($assigned:literal) => {
        personal_query!(
            "$1::int,NULL::text,", $assigned,
            ",'{}'::int[],'{}'::text[],''::text,'dueDate'::text,false,$2::bigint,$3::bigint,$4::boolean,false,'{}'::int[],'{}'::int[]"
        )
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
    read_access(&mut db, id, user.id).await?;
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

#[cfg(test)]
mod performance_reference;
pub async fn workload(State(app): Db, Query(params): Params) -> ApiResult<Json<Vec<Value>>> {
    let query =
        crate::workload_query::WorkloadQuery::parse(&Filters(params)).map_err(|_| INVALID)?;
    let rows = sqlx::query_scalar(include_str!("workload.sql"))
        .bind(query.users)
        .bind(query.start.to_rfc3339())
        .bind(query.end.to_rfc3339())
        .bind(query.debt.map(|d| d.to_rfc3339()))
        .bind(query.production_only)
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
    let assigned =
        executor.is_some() || f.choice("scope", &["assigned", "created"], "created")? == "assigned";
    let search = f.search()?;
    let sort = f.choice(
        "sortBy",
        &["startDate", "dueDate", "productionDelay"],
        "dueDate",
    )?;
    let descending = f.choice("sortDirection", &["asc", "desc"], "asc")? == "desc";
    let options = f.flag("includeColumnOptions")? && offset == 0 && executor.is_none();
    let projects = f.ids("projectIds", usize::MAX)?;
    let assignees = f.ids("assigneeIds", usize::MAX)?;
    let unfiltered = cols.is_empty()
        && statuses.is_empty()
        && search.is_empty()
        && projects.is_empty()
        && assignees.is_empty();
    let query = if executor.is_none() && !ids_only && unfiltered && sort == "dueDate" && !descending
    {
        sqlx::query_scalar(if assigned {
            default_list!("true")
        } else {
            default_list!("false")
        })
        .bind(user)
        .bind(i64::from(limit))
        .bind(i64::from(offset))
        .bind(options)
    } else {
        sqlx::query_scalar(personal_query!(
            "$1::int,$2::text,$3::boolean,$4::int[],$5::text[],$6::text,$7::text,$8::boolean,",
            "$9::bigint,$10::bigint,$11::boolean,$12::boolean,$13::int[],$14::int[]"
        ))
        .bind(user)
        .bind(executor.map(|e| e.to_string()))
        .bind(assigned)
        .bind(cols)
        .bind(statuses)
        .bind(search)
        .bind(sort)
        .bind(descending)
        .bind(i64::from(limit))
        .bind(i64::from(offset))
        .bind(options)
        .bind(ids_only)
        .bind(projects)
        .bind(assignees)
    };
    let mut result: Value = query.fetch_one(&app.db).await?;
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
    let (filters, id) = executor_filters(Filters(params))?;
    page(&app, &user, &headers, filters, Some(id.ok_or(INVALID)?)).await
}

pub(crate) fn executor_filters(mut filters: Filters) -> ApiResult<(Filters, Option<i32>)> {
    let id = filters.number("erpUserId", 1, i32::MAX)?;
    filters.0.retain(|(k, _)| k == "limit" || k == "offset");
    filters.0.push(("scope".into(), "assigned".into()));
    Ok((filters, id))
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
    let q = crate::column_query::ColumnQuery::parse(&f).map_err(|_| INVALID)?;
    q.validate_ranges()?;
    let archive = q.archived;
    let flat = archive || (q.children && q.flat_subtasks);
    let (limit, offset) = (q.limit, q.offset);
    let mut tx = snapshot(&app).await?;
    let (project,board_archived)=sqlx::query_as::<_,(i32,bool)>(r#"SELECT b.project_id,b."deletedAt" IS NOT NULL FROM board_columns c JOIN boards b ON b.id=c.board_id
        WHERE c.id=$1 AND c."deletedAt" IS NULL AND ($2 OR b."deletedAt" IS NULL)"#).bind(id).bind(archive).fetch_optional(&mut *tx).await?.ok_or(ApiError(StatusCode::NOT_FOUND,"Колонка не найдена"))?;
    read_access(&mut tx, project, user.id).await?;
    let search = q.search;
    let number = search
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|s| s.parse::<i32>().ok());
    let (total, roots, ids) =
        sqlx::query_as::<_, (i64, i64, Vec<i32>)>(include_str!("column_tasks.sql"))
            .bind(id)
            .bind(archive)
            .bind(board_archived)
            .bind(flat)
            .bind(q.children)
            .bind(search)
            .bind(number)
            .bind(q.assignee_ids)
            .bind(q.creator_ids)
            .bind(q.priorities)
            .bind(q.tag_ids)
            .bind(q.start_from.map(|d| d.to_rfc3339()))
            .bind(q.start_to.map(|d| d.to_rfc3339()))
            .bind(q.due_from.map(|d| d.to_rfc3339()))
            .bind(project)
            .bind(q.due_to.map(|d| d.to_rfc3339()))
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
