use crate::{
    activity::{self, Event},
    browse::PROJECT_MISSING,
    http::{ApiResult, App, Db, User},
    planning,
    task_fields::*,
    tasks,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub struct Context {
    pub project: i32,
    pub board: i32,
    pub column: i32,
    pub board_archived: bool,
    pub rules: Value,
    pub defs: Value,
}

pub async fn context(
    db: &mut PgConnection,
    column: i32,
    user: i32,
    archive: bool,
) -> ApiResult<Context> {
    let (project,board,del,rules,defs)=sqlx::query_as::<_,(i32,i32,bool,Option<Value>,Value)>(r#"SELECT p.id,b.id,b."deletedAt" IS NOT NULL,p.task_permissions,p.task_attribute_definitions
        FROM board_columns c JOIN boards b ON b.id=c.board_id JOIN projects p ON p.id=b.project_id
        WHERE c.id=$1 AND c."deletedAt" IS NULL AND ($3 OR b."deletedAt" IS NULL) AND p."deletedAt" IS NULL
        AND (p.created_by_id=$2 OR EXISTS(SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=$2)) FOR NO KEY UPDATE OF p FOR SHARE OF b,c"#)
        .bind(column).bind(user).bind(archive).fetch_optional(db).await?.ok_or(PROJECT_MISSING)?;
    let rules = scope(&rules.unwrap_or(Value::Null), board).clone();
    Ok(Context {
        project,
        board,
        column,
        board_archived: del,
        rules,
        defs,
    })
}
pub async fn existing(
    db: &mut PgConnection,
    id: i32,
    user: i32,
    archive: bool,
) -> ApiResult<(Context, Value)> {
    let (ctx, card, _) = existing_with_deadline(db, id, user, archive).await?;
    Ok((ctx, card))
}

async fn existing_with_deadline(
    db: &mut PgConnection,
    id: i32,
    user: i32,
    archive: bool,
) -> ApiResult<(Context, Value, Option<chrono::DateTime<chrono::Utc>>)> {
    let (col, observed_due) = sqlx::query_as::<_, (i32, Option<String>)>(
        r#"SELECT column_id, (to_jsonb(due_date)#>>'{}') FROM tasks WHERE id=$1 AND ($2 OR "deletedAt" IS NULL)"#,
    )
    .bind(id)
    .bind(archive)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(MISSING)?;
    let ctx = context(db, col, user, archive).await?;
    let deleted=sqlx::query_scalar::<_,bool>(r#"SELECT "deletedAt" IS NOT NULL FROM tasks WHERE id=$1 AND column_id=$2 AND ($3 OR "deletedAt" IS NULL) FOR UPDATE"#)
        .bind(id).bind(col).bind(archive).fetch_optional(&mut *db).await?.ok_or(MISSING)?;
    let mut card = tasks::cards(db, vec![id], deleted, ctx.board_archived, ctx.project)
        .await?
        .pop()
        .ok_or(MISSING)?;
    for (k, ids, field) in [
        ("assignees", "assigneeIds", "userId"),
        ("tags", "tagIds", "projectTagId"),
    ] {
        let mut keys: Vec<_> = card[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row[field].as_i64())
            .collect();
        keys.sort_unstable();
        card[ids] = json!(keys);
    }
    Ok((
        ctx,
        card,
        observed_due.as_deref().and_then(crate::time::parse_date),
    ))
}
pub async fn result(db: &mut PgConnection, id: i32, ctx: &Context) -> ApiResult<Value> {
    let mut row = tasks::cards(db, vec![id], false, false, ctx.project)
        .await?
        .pop()
        .ok_or(MISSING)?;
    row["column"] = json!({"id":row["columnId"],"boardId":ctx.board});
    Ok(row)
}
pub async fn allocate(db: &mut PgConnection, project: i32, count: i32) -> ApiResult<i32> {
    Ok(sqlx::query_scalar(r#"UPDATE projects SET task_counter=greatest(task_counter,coalesce((SELECT max(t.task_number) FROM tasks t
        JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id WHERE b.project_id=$1),0))+$2,"updatedAt"=now()
        WHERE id=$1 RETURNING task_counter-$2+1"#).bind(project).bind(count).fetch_one(db).await?)
}
pub async fn emit_events(app: &App, events: Vec<(i32, Vec<i32>)>) {
    for (id, users) in events {
        app.realtime.activity(&users, false, id).await;
    }
}
async fn relations(db: &mut PgConnection, id: i32, state: &Value, body: &Value) -> ApiResult<()> {
    if body.get("assigneeIds").is_some() {
        let selected = ids(&state["assigneeIds"])?;
        sqlx::query("DELETE FROM task_assignees WHERE task_id=$1 AND NOT (user_id=ANY($2))")
            .bind(id)
            .bind(&selected)
            .execute(&mut *db)
            .await?;
        sqlx::query(r#"INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") SELECT $1,u,now(),now() FROM unnest($2::int[]) u WHERE NOT EXISTS(SELECT FROM task_assignees a WHERE a.task_id=$1 AND a.user_id=u)"#)
            .bind(id).bind(&selected).execute(&mut *db).await?;
    }
    if body.get("tagIds").is_some() {
        let selected = ids(&state["tagIds"])?;
        sqlx::query("DELETE FROM task_tags WHERE task_id=$1 AND NOT (project_tag_id=ANY($2))")
            .bind(id)
            .bind(&selected)
            .execute(&mut *db)
            .await?;
        sqlx::query(r#"INSERT INTO task_tags(task_id,project_tag_id,"createdAt","updatedAt") SELECT $1,t,now(),now() FROM unnest($2::int[]) t WHERE NOT EXISTS(SELECT FROM task_tags a WHERE a.task_id=$1 AND a.project_tag_id=t)"#)
            .bind(id).bind(&selected).execute(db).await?;
    }
    Ok(())
}
async fn save(db: &mut PgConnection, id: i32, v: &Value, patch: &Value) -> ApiResult<()> {
    sqlx::query(r#"UPDATE tasks SET title=$2::jsonb->>'title',description=$2::jsonb->>'description',priority=($2::jsonb->>'priority')::enum_tasks_priority,
        approval_status=($2::jsonb->>'approvalStatus')::enum_tasks_approval_status,due_date=CASE WHEN $5 THEN ($2::jsonb->>'dueDate')::timestamptz ELSE due_date END,
        start_date=CASE WHEN $6 THEN ($2::jsonb->>'startDate')::timestamptz ELSE start_date END,
        start_date_revision=start_date_revision+CASE WHEN $6 AND date_trunc('milliseconds',start_date) IS DISTINCT FROM ($2::jsonb->>'startDate')::timestamptz THEN 1 ELSE 0 END,
        custom_attribute_values=$2::jsonb->'customAttributeValues',linked_entity=nullif($2::jsonb->'linkedEntity','null'::jsonb),time_norm_minutes=($2::jsonb->>'timeNormMinutes')::int,
        parent_task_id=($2::jsonb->>'parentTaskId')::int,controller_ids=$3,responsible_ids=$4,"updatedAt"=now() WHERE id=$1"#)
        .bind(id).bind(v).bind(ids(&v["controllerIds"])?).bind(ids(&v["responsibleIds"])?).bind(patch.get("dueDate").is_some()).bind(patch.get("startDate").is_some()).execute(db).await?;
    Ok(())
}
async fn create_inner(
    app: &App,
    user: i32,
    column: Option<i32>,
    parent: Option<i32>,
    body: Value,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let mut tx = app.db.begin().await?;
    let ctx = match (column, parent) {
        (Some(col), None) => context(&mut tx, col, user, false).await?,
        (None, Some(parent)) => existing(&mut tx, parent, user, false).await?.0,
        _ => return Err(INVALID),
    };
    if !allow_create(&ctx.rules, ctx.column, user) {
        return Err(DENIED);
    }
    crate::validation::title(&body, true, true)?;
    if body.get("parentTaskId").is_some() || body.get("customAttributeChanges").is_some() {
        return Err(INVALID);
    }
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut state = json!({"description":"","priority":"","approvalStatus":"","startDate":now,"dueDate":now,"parentTaskId":parent,
        "columnId":ctx.column,"controllerIds":[user],"responsibleIds":[],"assigneeIds":[],"tagIds":[],"customAttributeValues":{}});
    apply(&mut tx, ctx.project, &ctx.defs, &mut state, &body).await?;
    if body["dueDate"].is_null() {
        state["dueDate"] = state["startDate"].clone()
    }
    let mut controllers = ids(&state["controllerIds"])?;
    if !controllers.contains(&user) {
        controllers.push(user);
        controllers.sort_unstable();
    }
    state["controllerIds"] = json!(controllers);
    let num = allocate(&mut tx, ctx.project, 1).await?;
    if parent.is_none() {
        sqlx::query(r#"UPDATE tasks SET "order"="order"+1,"updatedAt"=now() WHERE column_id=$1 AND parent_task_id IS NULL AND "deletedAt" IS NULL"#).bind(ctx.column).execute(&mut *tx).await?;
    }
    let id=sqlx::query_scalar(r#"INSERT INTO tasks(task_number,title,description,priority,approval_status,due_date,start_date,custom_attribute_values,linked_entity,
        column_id,parent_task_id,"order",created_by_id,responsible_ids,controller_ids,time_norm_minutes,"createdAt","updatedAt")
        VALUES($1,$2::jsonb->>'title',$2::jsonb->>'description',($2::jsonb->>'priority')::enum_tasks_priority,($2::jsonb->>'approvalStatus')::enum_tasks_approval_status,($2::jsonb->>'dueDate')::timestamptz,
        ($2::jsonb->>'startDate')::timestamptz,$2::jsonb->'customAttributeValues',nullif($2::jsonb->'linkedEntity','null'::jsonb),$3,$4,0,$5,$6,$7,($2::jsonb->>'timeNormMinutes')::int,now(),now()) RETURNING id"#)
        .bind(num).bind(&state).bind(ctx.column).bind(parent).bind(user).bind(ids(&state["responsibleIds"])?).bind(controllers).fetch_one(&mut *tx).await?;
    relations(&mut tx, id, &state, &body).await?;
    let before = json!({"responsibleIds":[],"controllerIds":[],"tagIds":[],"assigneeIds":[]});
    let mut metadata = json!({"taskNumber":num});
    if let Some(p) = parent {
        metadata["parentTaskId"] = p.into()
    }
    let mut events = vec![
        activity::record(
            &mut tx,
            Event {
                project: ctx.project,
                task: id,
                actor: Some(user),
                action: "created",
                changes: changes(&before, &state, FIELDS),
                metadata,
            },
        )
        .await?,
    ];
    if let Some(p) = parent {
        events.push(activity::record(&mut tx,Event{project:ctx.project,task:p,actor:Some(user),action:"updated",changes:json!([]),
        metadata:json!({"eventType":"subtask_created","subtaskId":id,"subtaskTitle":state["title"],"taskNumber":num})}).await?);
    }
    let row = result(&mut tx, id, &ctx).await?;
    planning::invalidate(&mut tx).await?;
    tx.commit().await?;
    emit_events(app, events).await;
    app.realtime.board(ctx.board, "task:created", &row).await;
    Ok((StatusCode::CREATED, Json(row)))
}
pub async fn create(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(v): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    create_inner(&app, user.id, Some(id), None, v).await
}
pub async fn subtask(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(v): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    create_inner(&app, user.id, None, Some(id), v).await
}

pub async fn update(
    State(app): Db,
    Extension(user): User,
    Path(task_id): Path<i32>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let (ctx, before, observed_due) =
        existing_with_deadline(&mut tx, task_id, user.id, false).await?;
    allow_edit(&body, &before, &ctx.rules, user.id)?;
    let mut state = before.clone();
    apply(&mut tx, ctx.project, &ctx.defs, &mut state, &body).await?;
    // A concurrent deadline edit must see the same date-order check whichever writer locks first.
    if body.get("startDate").is_some()
        && body.get("dueDate").is_none()
        && observed_due != before["dueDate"].as_str().and_then(crate::time::parse_date)
    {
        validate_date_order(&state)?;
    }
    if state["parentTaskId"] != before["parentTaskId"] {
        crate::task_move::reparent(&mut tx, &ctx, &before, &mut state, user.id).await?;
    }
    save(&mut tx, task_id, &state, &body).await?;
    relations(&mut tx, task_id, &state, &body).await?;
    let delta = update_changes(&before, &state);
    let mut events = vec![];
    if delta.as_array().is_some_and(|v| !v.is_empty()) {
        events.push(
            activity::record(
                &mut tx,
                Event {
                    project: ctx.project,
                    task: task_id,
                    actor: Some(user.id),
                    action: "updated",
                    changes: delta,
                    metadata: json!({"taskNumber":state["taskNumber"]}),
                },
            )
            .await?,
        );
        planning::invalidate(&mut tx).await?;
    }
    let row = result(&mut tx, task_id, &ctx).await?;
    tx.commit().await?;
    emit_events(&app, events).await;
    app.realtime.board(ctx.board, "task:updated", &row).await;
    Ok(Json(row))
}
