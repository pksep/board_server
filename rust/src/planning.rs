use crate::browse::dates;
use anyhow::{Result as AnyResult, ensure};
use lapin::{BasicProperties, Channel, Confirmation, options::BasicPublishOptions};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::time::Duration;

pub const READ: &str = "board.production-planning.read";
pub const DATES: &str = "board.production-planning.dates";
const CHANGED: &str = "board.production-planning.changed";

pub async fn invalidate(db: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO public.board_planning_outbox(pending,revision) VALUES(true,1)
        ON CONFLICT(pending) DO UPDATE SET revision=board_planning_outbox.revision+1",
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn publisher(db: &PgPool, channel: &Channel) -> AnyResult<()> {
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Err(error) = publish_pending(db, channel).await {
            eprintln!("Planning change delivery failed: {error}");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

async fn publish_pending(db: &PgPool, channel: &Channel) -> AnyResult<()> {
    let revision: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM public.board_planning_outbox WHERE pending")
            .fetch_optional(db)
            .await?;
    if let Some(revision) = revision {
        // ERP uses the routing key. Consumers of the shared exchange also receive a valid Nest event.
        let body = serde_json::to_vec(&json!({"pattern":CHANGED,"data":{}}))?;
        let confirmed = channel
            .basic_publish(
                "erp".into(),
                CHANGED.into(),
                BasicPublishOptions::default(),
                &body,
                BasicProperties::default()
                    .with_delivery_mode(2)
                    .with_content_type("application/json".into()),
            )
            .await?
            .await?;
        ensure!(
            matches!(confirmed, Confirmation::Ack(_)),
            "broker did not confirm planning change"
        );
        sqlx::query("DELETE FROM public.board_planning_outbox WHERE pending AND revision=$1")
            .bind(revision)
            .execute(db)
            .await?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Work {
    resource_id: i64,
    task_ids: Vec<i64>,
    actor_erp_id: Option<i64>,
    include_assigned: Option<bool>,
    executor_list: Option<ExecutorList>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(untagged)]
enum ExecutorList {
    Scope(String),
    Tasks(Vec<i64>),
}

fn numeric(id: i64) -> bool {
    (1..=9_007_199_254_740_991).contains(&id)
}

enum WorkRead {
    Items(Vec<Value>),
    Error(&'static str, u16),
}

pub async fn read(db: &PgPool, body: Value) -> Result<Value, sqlx::Error> {
    read_with(body, |work| query_work(db, work)).await
}

async fn read_with<F, Fut>(body: Value, reader: F) -> Result<Value, sqlx::Error>
where
    F: FnOnce(Work) -> Fut,
    Fut: Future<Output = Result<WorkRead, sqlx::Error>>,
{
    let invalid = json!({"error":"Некорректный запрос работ исполнителя","status":400});
    if ["actorErpId", "includeAssigned", "executorList"]
        .iter()
        .any(|key| body.get(key).is_some_and(Value::is_null))
    {
        return Ok(invalid);
    }
    let Ok(work) = serde_json::from_value::<Work>(body) else {
        return Ok(invalid);
    };
    if !numeric(work.resource_id)
        || work.task_ids.len() > 10000
        || work.task_ids.iter().any(|&id| !numeric(id))
        || work
            .actor_erp_id
            .is_some_and(|id| !numeric(id) || work.include_assigned == Some(true))
        || (work.task_ids.is_empty() && work.include_assigned != Some(true))
        || match &work.executor_list {
            Some(ExecutorList::Scope(scope)) => {
                scope != "all" || work.include_assigned != Some(true)
            }
            Some(ExecutorList::Tasks(ids)) => {
                ids.len() > 10000 || ids.iter().any(|&id| !numeric(id))
            }
            None => false,
        }
    {
        return Ok(invalid);
    }
    let list_requested = work.executor_list.is_some();
    Ok(match reader(work).await? {
        WorkRead::Items(items) if list_requested => {
            json!({"items":items,"executorListIncluded":true})
        }
        WorkRead::Items(items) => json!({"items":items}),
        WorkRead::Error(message, status) => json!({"error":message,"status":status}),
    })
}
pub fn resources(ids: &[i32]) -> Value {
    json!({"resourceIds":ids})
}
async fn query_work(db: &PgPool, work: Work) -> Result<WorkRead, sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    if let Some(actor) = work.actor_erp_id {
        let id: Option<i32> =
            sqlx::query_scalar("SELECT id FROM users WHERE erp_id=$1 AND ban=false")
                .bind(actor.to_string())
                .fetch_optional(&mut *tx)
                .await?;
        let Some(user) = id else {
            return Ok(WorkRead::Error("Пользователь доски не найден", 403));
        };
        let rows=sqlx::query_as::<_,(i32,i32,Option<Value>,bool,bool,bool,bool)>(r#"SELECT t.id,b.id,p.task_permissions,
            p.created_by_id=$2 OR EXISTS(SELECT FROM project_members WHERE project_id=p.id AND user_id=$2),
            $2=ANY(coalesce(t.controller_ids,ARRAY[t.created_by_id])), $2=ANY(coalesce(t.responsible_ids,'{}')),
            EXISTS(SELECT FROM task_assignees WHERE task_id=t.id AND user_id=$2)
            FROM tasks t JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id JOIN projects p ON p.id=b.project_id
            WHERE t.id=ANY($1) AND t."deletedAt" IS NULL AND c."deletedAt" IS NULL AND b."deletedAt" IS NULL AND p."deletedAt" IS NULL"#)
            .bind(&work.task_ids).bind(user).fetch_all(&mut *tx).await?;
        let rows: std::collections::HashMap<_, _> =
            rows.into_iter().map(|r| (i64::from(r.0), r)).collect();
        for id in &work.task_ids {
            let Some((_, board, permissions, access, controller, responsible, assigned)) =
                rows.get(id)
            else {
                return Ok(WorkRead::Error("Задача не найдена", 404));
            };
            if !access {
                return Ok(WorkRead::Error("Проект не найден", 404));
            }
            let permissions = permissions.as_ref().unwrap_or(&Value::Null);
            let rules = permissions["boards"]
                .as_array()
                .and_then(|boards| {
                    boards
                        .iter()
                        .find(|b| b["boardId"].as_i64() == Some(i64::from(*board)))
                })
                .unwrap_or(permissions);
            if !assigned
                && ![
                    ("controller", *controller),
                    ("responsible", *responsible),
                    ("otherMember", !*controller && !*responsible),
                ]
                .iter()
                .any(|(role, has)| *has && rules[role]["canEditAttributes"] != false)
            {
                return Ok(WorkRead::Error(
                    "Ваша роль не может изменять атрибуты этой задачи",
                    403,
                ));
            }
        }
    }
    let (all, listed): (bool, &[i64]) = match &work.executor_list {
        Some(ExecutorList::Scope(_)) => (true, &[]),
        Some(ExecutorList::Tasks(ids)) => (false, ids),
        None => (false, &[]),
    };
    let rows=sqlx::query_scalar(r#"SELECT jsonb_build_object('taskId',t.id,'title',t.title,'timeNormMinutes',coalesce(t.time_norm_minutes,0),
        'dueDate',t.due_date,'startDate',t.start_date,'startDateRevision',t.start_date_revision) FROM tasks t
        JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id JOIN projects p ON p.id=b.project_id
        JOIN users u ON u.erp_id=$1 AND u.ban=false
        CROSS JOIN LATERAL (SELECT $4 OR t.id=ANY($5::bigint[]) AS from_executor_list) request
        WHERE t."deletedAt" IS NULL AND c."deletedAt" IS NULL AND b."deletedAt" IS NULL AND p."deletedAt" IS NULL
        AND EXISTS(SELECT FROM project_members WHERE project_id=p.id AND user_id=u.id)
        AND EXISTS(SELECT FROM task_assignees WHERE task_id=t.id AND user_id=u.id)
        AND (request.from_executor_list OR t.time_norm_minutes>0)
        AND CASE
            WHEN p.show_in_production AND cardinality(p.production_in_progress_column_ids)>0 THEN c.id=ANY(p.production_in_progress_column_ids)
            ELSE request.from_executor_list OR c.status IS NOT DISTINCT FROM 'in_progress' END
        AND ($2 OR t.id=ANY($3)) ORDER BY t.id"#)
        .bind(work.resource_id.to_string()).bind(work.include_assigned.unwrap_or(false)).bind(&work.task_ids)
        .bind(all).bind(listed).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(WorkRead::Items(rows.into_iter().map(dates).collect()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Projection {
    resource_id: i32,
    version: String,
    tasks: Vec<Value>,
}

pub enum ProjectionError {
    Invalid,
    Database(sqlx::Error),
}
impl From<sqlx::Error> for ProjectionError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value)
    }
}

pub async fn apply_dates(db: &PgPool, body: Value) -> Result<(), ProjectionError> {
    let p: Projection = serde_json::from_value(body).map_err(|_| ProjectionError::Invalid)?;
    if p.resource_id <= 0
        || p.version.is_empty()
        || p.version.len() > 18
        || !p.version.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(ProjectionError::Invalid);
    }
    let version = p
        .version
        .parse::<i64>()
        .map_err(|_| ProjectionError::Invalid)?;
    let mut tasks = Vec::with_capacity(p.tasks.len());
    for t in p.tasks {
        let id = t["taskId"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&n| n > 0)
            .ok_or(ProjectionError::Invalid)?;
        let time = match t.get("startTime") {
            Some(Value::Null) => None,
            Some(Value::String(raw)) => Some(
                crate::time::parse_date(raw)
                    .ok_or(ProjectionError::Invalid)?
                    .to_rfc3339(),
            ),
            _ => return Err(ProjectionError::Invalid),
        };
        tasks.push(json!({"task_id":id,"start_time":time}));
    }
    let mut tx = db.begin().await?;
    let updated=sqlx::query("INSERT INTO production_queue_versions(resource_id,version) VALUES($1,$2)
        ON CONFLICT(resource_id) DO UPDATE SET version=excluded.version WHERE production_queue_versions.version<excluded.version")
        .bind(p.resource_id).bind(version).execute(&mut *tx).await?;
    if updated.rows_affected() > 0 {
        sqlx::query("WITH dates AS (SELECT * FROM jsonb_to_recordset($1) AS d(task_id integer,start_time timestamptz))
            UPDATE task_assignees a SET production_start_date=(SELECT d.start_time FROM dates d WHERE d.task_id=a.task_id LIMIT 1)
            FROM users u WHERE u.id=a.user_id AND u.erp_id=$2")
            .bind(json!(tasks)).bind(p.resource_id.to_string()).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod provider_reference;
