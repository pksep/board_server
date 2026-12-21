use crate::{
    browse::dates,
    http::{ApiError, ApiResult, Db, User},
    realtime::Realtime,
};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};

const ACCESS: &str = r#"WITH accessible AS (SELECT id FROM projects p WHERE p."deletedAt" IS NULL AND
    (p.created_by_id=$1 OR EXISTS(SELECT FROM project_members pm WHERE pm.project_id=p.id AND pm.user_id=$1)))"#;
const SOURCE: &str = r#"FROM activity_events e LEFT JOIN activity_event_recipients r ON r.event_id=e.id AND r.user_id=$1
    JOIN tasks t ON e.entity_type='task' AND t.id=public.activity_task_entity_id(e.entity_id) JOIN board_columns c ON c.id=t.column_id
    JOIN boards b ON b.id=c.board_id JOIN projects p ON p.id=e.project_id JOIN accessible src ON src.id=p.id
    JOIN accessible dest ON dest.id=b.project_id"#;

pub const COMMENT: &str = "board.task-comment.created";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Feed {
    scope: Option<String>,
    before_id: Option<i32>,
    after_id: Option<i32>,
    limit: Option<i32>,
    history: Option<bool>,
    search: Option<String>,
    from: Option<String>,
    through: Option<String>,
    erp_actor_ids: Option<String>,
}

pub async fn feed(
    State(app): Db,
    Extension(user): User,
    Query(q): Query<Feed>,
) -> ApiResult<Json<Value>> {
    let scope = q.scope.as_deref().unwrap_or("mine");
    let size = q.limit.unwrap_or(50);
    let history = q.history.unwrap_or(false);
    let search = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if !matches!(scope, "all" | "mine" | "notifications")
        || !(1..=100).contains(&size)
        || q.before_id.is_some_and(|i| i < 1)
        || q.after_id.is_some_and(|i| i < 0)
        || (q.before_id.is_some() && q.after_id.is_some())
        || (history && (scope != "all" || q.after_id.is_some()))
        || search.is_some_and(|s| s.chars().count() > 200)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Некорректная страница истории",
        ));
    }
    let invalid_filter = || ApiError(StatusCode::BAD_REQUEST, "Некорректный фильтр истории");
    let parse_date = |date: Option<&str>| {
        date.map(|value| {
            DateTime::parse_from_rfc3339(value)
                .map(|date| date.with_timezone(&Utc).to_rfc3339())
                .map_err(|_| invalid_filter())
        })
        .transpose()
    };
    let from = parse_date(q.from.as_deref())?;
    let through = parse_date(q.through.as_deref())?;
    let actor_ids = q
        .erp_actor_ids
        .as_deref()
        .map(|ids| {
            ids.split(',')
                .map(|value| {
                    value
                        .parse::<i32>()
                        .ok()
                        .filter(|id| *id > 0)
                        .map(|id| id.to_string())
                        .ok_or_else(invalid_filter)
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let pattern = search.map(|s| {
        format!(
            "%{}%",
            s.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        )
    });
    let mut prefs = json!({});
    if scope == "notifications" {
        let erp: Option<String> = sqlx::query_scalar("SELECT erp_id FROM users WHERE id=$1")
            .bind(user.id)
            .fetch_optional(&app.db)
            .await?
            .flatten();
        if let Some(id) = erp.and_then(|s| s.parse::<i64>().ok()).filter(|v| *v > 0) {
            prefs = app.rpc.preferences(id).await.map_err(|_| {
                ApiError(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Настройки уведомлений недоступны",
                )
            })?;
        }
        if prefs.as_object().is_some_and(|p| p.is_empty()) {
            return Ok(Json(
                json!({"items":[],"nextCursor":null,"accessibleProjectIds":[],"notificationSince":prefs}),
            ));
        }
    }
    let order = if history {
        r#"e."createdAt" DESC, e.id DESC"#
    } else if q.after_id.is_some() {
        "e.id ASC"
    } else {
        "e.id DESC"
    };
    let before = if history {
        format!(
            r#"($4::int IS NULL OR (e."createdAt", e.id) <
            (SELECT e."createdAt", e.id {SOURCE} WHERE e.id=$4))"#
        )
    } else {
        "($4::int IS NULL OR e.id<$4)".to_owned()
    };
    let sql = format!(
        r#"{ACCESS} SELECT jsonb_build_object('id',e.id,'projectId',e.project_id,'entityId',e.entity_id,'entityType',e.entity_type,
        'actionType',e.action_type,'actorUserId',e.actor_user_id,'changes',e.changes,'createdAt',e."createdAt",'readAt',r.read_at,
        'isRecipient',r.user_id IS NOT NULL AND ($2='notifications' OR r.history_visible),'notificationKind',r.notification_kind,
        'metadata',e.metadata || jsonb_build_object('activityBoardId',b.id),
        'actor',CASE WHEN u.id IS NOT NULL THEN jsonb_build_object('id',u.id,'login',u.login,'initial',u.initial,'image',u.image) END,
        'taskId',t.id,'taskProjectId',dest.id,'taskTitle',coalesce(e.metadata->>'activityTaskTitle',t.title),
        'taskNumber',coalesce((e.metadata->>'activityTaskNumber')::int,t.task_number),'projectPrefix',coalesce(e.metadata->>'activityProjectPrefix',p.prefix))
        || CASE WHEN $11::boolean THEN jsonb_build_object('erpActorId',u.erp_id) ELSE jsonb_build_object() END
        {SOURCE} LEFT JOIN users u ON u.id=e.actor_user_id
        JOIN projects current_project ON current_project.id=dest.id
        WHERE ($2<>'mine' OR r.history_visible) AND
        ($2<>'notifications' OR (r.user_id=$1 AND r.notification_kind IS NOT NULL AND ($3::jsonb->>r.notification_kind)::timestamptz
            <=coalesce((e.metadata->>'commentCreatedAt')::timestamptz,e."createdAt")))
        AND {before} AND ($5::int IS NULL OR e.id>$5)
        AND ($7::text IS NULL OR e."createdAt">=$7::timestamptz)
        AND ($8::text IS NULL OR e."createdAt"<=$8::timestamptz)
        AND ($9::text[] IS NULL OR u.erp_id=ANY($9))
        AND ($10::text IS NULL OR t.title ILIKE $10 OR e.metadata->>'activityTaskTitle' ILIKE $10
             OR concat(current_project.prefix,'-',t.task_number) ILIKE $10
             OR concat(e.metadata->>'activityProjectPrefix','-',e.metadata->>'activityTaskNumber') ILIKE $10
             OR t.task_number::text ILIKE $10)
        ORDER BY {order} LIMIT $6"#
    );
    let mut tx = crate::browse::snapshot(&app).await?;
    let projects: Vec<i32> =
        sqlx::query_scalar(&format!("{ACCESS} SELECT id FROM accessible ORDER BY id"))
            .bind(user.id)
            .fetch_all(&mut *tx)
            .await?;
    // No history is visible without access; avoid scanning events on this path.
    if projects.is_empty() {
        tx.commit().await?;
        let mut result = json!({"items":[],"nextCursor":null,"accessibleProjectIds":[]});
        if history {
            result["history"] = json!(true);
        }
        if scope == "notifications" {
            result["notificationSince"] = prefs;
        }
        return Ok(Json(result));
    }
    let mut rows: Vec<Value> = sqlx::query_scalar(&sql)
        .bind(user.id)
        .bind(scope)
        .bind(&prefs)
        .bind(q.before_id)
        .bind(q.after_id)
        .bind(size + 1)
        .bind(from)
        .bind(through)
        .bind(actor_ids)
        .bind(pattern)
        .bind(history)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let more = rows.len() > size as usize;
    rows.truncate(size as usize);
    let cursor = if more {
        rows.last().map(|v| v["id"].clone())
    } else {
        None
    };
    let mut result = json!({"items":rows.into_iter().map(dates).collect::<Vec<_>>(),"nextCursor":cursor,"accessibleProjectIds":projects});
    if history {
        result["history"] = json!(true);
    }
    if scope == "notifications" {
        result["notificationSince"] = prefs;
    }
    Ok(Json(result))
}

pub async fn counts(State(app): Db, Extension(user): User) -> ApiResult<Json<Value>> {
    let sql = format!(
        "{ACCESS} SELECT e.project_id,count(*) {SOURCE} WHERE r.history_visible AND r.read_at IS NULL GROUP BY e.project_id"
    );
    let rows = sqlx::query_as::<_, (i32, i64)>(&sql)
        .bind(user.id)
        .fetch_all(&app.db)
        .await?;
    let mut total = 0;
    let mut projects = json!({});
    for (id, count) in rows {
        total += count;
        projects[id.to_string()] = json!(count);
    }
    Ok(Json(json!({"total":total,"projects":projects})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    task_id: Option<i32>,
    project_id: Option<i32>,
    through_event_id: Option<i32>,
}

pub async fn mark(
    State(app): Db,
    Extension(user): User,
    Json(q): Json<Mark>,
) -> ApiResult<Json<Value>> {
    if q.task_id.is_some() == q.project_id.is_some()
        || [q.task_id, q.project_id, q.through_event_id]
            .into_iter()
            .flatten()
            .any(|i| i <= 0)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Укажите задачу или проект для прочтения",
        ));
    }
    let sql = format!(
        r#"{ACCESS},marked AS (UPDATE activity_event_recipients r SET read_at=now()
        WHERE r.user_id=$1 AND r.read_at IS NULL AND r.event_id IN(SELECT e.id {SOURCE} WHERE r.user_id=$1
        AND ($2::int IS NULL OR public.activity_task_entity_id(e.entity_id)=$2)
        AND ($3::int IS NULL OR e.project_id=$3) AND e.id<=coalesce($4,(SELECT max(id) FROM activity_events))) RETURNING event_id)
        SELECT coalesce(max(event_id),0)::int FROM marked"#
    );
    let through: i32 = sqlx::query_scalar(&sql)
        .bind(user.id)
        .bind(q.task_id)
        .bind(q.project_id)
        .bind(q.through_event_id)
        .fetch_one(&app.db)
        .await?;
    app.realtime.activity(&[user.id], true, through).await;
    Ok(Json(json!({"throughEventId":through})))
}

pub async fn commit_events(
    tx: sqlx::Transaction<'_, sqlx::Postgres>,
    rt: &Realtime,
    events: Vec<(i32, Vec<i32>)>,
) -> Result<(), sqlx::Error> {
    tx.commit().await?;
    for (event, users) in events {
        rt.activity(&users, false, event).await;
    }
    Ok(())
}

pub struct Event<'a> {
    pub project: i32,
    pub task: i32,
    pub actor: Option<i32>,
    pub action: &'a str,
    pub changes: Value,
    pub metadata: Value,
}

pub async fn record(db: &mut PgConnection, e: Event<'_>) -> Result<(i32, Vec<i32>), sqlx::Error> {
    let changes = e.changes.as_array().map(Vec::as_slice).unwrap_or_default();
    let values = |field: &str, side: &str| -> Vec<i32> {
        changes
            .iter()
            .find(|c| c["field"] == field)
            .and_then(|c| c[side].as_array())
            .into_iter()
            .flatten()
            .filter_map(|i| i.as_i64().and_then(|v| i32::try_from(v).ok()))
            .collect()
    };
    let mut additional = values("assigneeIds", "before");
    additional.extend(values("assigneeIds", "after"));
    let previous = values("responsibleIds", "before");
    let mut new_resp = values("responsibleIds", "after");
    new_resp.retain(|id| !previous.contains(id));
    let moved = matches!(e.action, "moved" | "updated")
        && e.metadata["direction"] != "out"
        && changes
            .iter()
            .any(|c| matches!(c["field"].as_str(), Some("columnId" | "boardId")));
    let kind = if e.action == "commented" {
        Some("commented")
    } else if moved {
        Some("moved")
    } else {
        None
    };
    let old_number = if e.metadata["direction"] == "out" {
        changes
            .iter()
            .find(|c| c["field"] == "taskNumber")
            .and_then(|c| c["before"].as_i64())
            .and_then(|n| i32::try_from(n).ok())
    } else {
        None
    };
    let id=sqlx::query_scalar(r#"INSERT INTO activity_events(project_id,entity_type,entity_id,action_type,actor_user_id,changes,metadata,"createdAt")
        VALUES($1,'task',$2,$3,$4,$5,$6::jsonb || coalesce((SELECT jsonb_build_object('activityTaskTitle',t.title,'activityTaskNumber',coalesce($7,t.task_number),'activityProjectPrefix',p.prefix)
        FROM tasks t JOIN projects p ON p.id=$1 WHERE t.id=$8),'{}'::jsonb),now()) RETURNING id"#)
        .bind(e.project).bind(e.task.to_string()).bind(e.action).bind(e.actor).bind(&e.changes).bind(&e.metadata).bind(old_number).bind(e.task).fetch_one(&mut *db).await?;
    let recipients=sqlx::query_scalar("WITH history AS(SELECT user_id FROM task_assignees WHERE task_id=$1 UNION SELECT id FROM users WHERE id=ANY($2)),
        responsible AS(SELECT u.id AS user_id FROM tasks t JOIN users u ON u.id=ANY(t.responsible_ids) WHERE t.id=$1)
        INSERT INTO activity_event_recipients(event_id,user_id,history_visible,notification_kind)
        SELECT $3,user_id,history.user_id IS NOT NULL,CASE WHEN user_id=$4 THEN NULL WHEN user_id=ANY($5) THEN 'assigned'
        WHEN responsible.user_id IS NOT NULL THEN $6 END FROM history FULL JOIN responsible USING(user_id)
        WHERE history.user_id IS NOT NULL OR (user_id IS DISTINCT FROM $4 AND (user_id=ANY($5) OR $6::text IS NOT NULL)) ON CONFLICT DO NOTHING RETURNING user_id")
        .bind(e.task).bind(additional).bind(id).bind(e.actor).bind(new_resp).bind(kind).fetch_all(db).await?;
    Ok((id, recipients))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    comment_id: String,
    task_id: i32,
    author_erp_id: i64,
    created_at: String,
}

pub async fn comment(db: &PgPool, rt: &Realtime, body: Value) -> Result<bool, sqlx::Error> {
    let Ok(c) = serde_json::from_value::<Comment>(body) else {
        return Ok(false);
    };
    if c.comment_id.is_empty()
        || c.comment_id.chars().count() > 128
        || c.task_id <= 0
        || c.author_erp_id <= 0
        || crate::time::parse_date(&c.created_at).is_none()
    {
        return Ok(false);
    }
    let mut tx = db.begin().await?;
    let location=sqlx::query_as::<_,(i32,i32)>(r#"SELECT b.project_id,u.id FROM tasks t JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id
        JOIN projects p ON p.id=b.project_id JOIN users u ON u.erp_id=$2 WHERE t.id=$1 AND t."deletedAt" IS NULL AND p."deletedAt" IS NULL
        AND (p.created_by_id=u.id OR EXISTS(SELECT FROM project_members WHERE project_id=p.id AND user_id=u.id)) FOR UPDATE OF t"#)
        .bind(c.task_id).bind(c.author_erp_id.to_string()).fetch_optional(&mut *tx).await?;
    let Some((project, actor)) = location else {
        return Ok(true);
    };
    let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM activity_events WHERE entity_type='task' AND entity_id=$1 AND action_type='commented' AND metadata->>'commentId'=$2)")
        .bind(c.task_id.to_string()).bind(&c.comment_id).fetch_one(&mut *tx).await?;
    if exists {
        return Ok(true);
    }
    let (id, people) = record(
        &mut tx,
        Event {
            project,
            task: c.task_id,
            actor: Some(actor),
            action: "commented",
            changes: json!([]),
            metadata: json!({"commentId":c.comment_id,"commentCreatedAt":c.created_at}),
        },
    )
    .await?;
    commit_events(tx, rt, vec![(id, people)]).await?;
    Ok(true)
}

#[cfg(test)]
mod reference;
