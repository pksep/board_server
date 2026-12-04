use crate::{
    activity::{Event, record},
    http::{ApiError, ApiResult, Db, User},
    planning,
    task_fields::*,
    task_write::{self as write, Context},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

async fn hierarchy(
    db: &mut PgConnection,
    root: i32,
    project: i32,
    archive: bool,
) -> ApiResult<Vec<i32>> {
    Ok(sqlx::query_scalar(r#"WITH RECURSIVE tree(id,depth,visited) AS (
        SELECT $1::int,0,ARRAY[$1::int] UNION ALL SELECT t.id,tree.depth+1,visited||t.id FROM tree JOIN tasks t ON t.parent_task_id=tree.id
        JOIN board_columns c ON c.id=t.column_id JOIN boards b ON b.id=c.board_id AND b.project_id=$2
        WHERE ($3 OR t."deletedAt" IS NULL) AND NOT t.id=ANY(visited))
        SELECT t.id FROM tree JOIN tasks t ON t.id=tree.id ORDER BY tree.depth,t.parent_task_id,t."order",t.id FOR UPDATE OF t"#)
        .bind(root).bind(project).bind(archive).fetch_all(db).await?)
}
fn check_move(task: &Value, user: i32, src: &Context, dest: &Context) -> ApiResult<()> {
    if src.column == dest.column {
        return Ok(());
    }
    let roles = roles(task, user);
    for (ctx, k) in [(src, "moveFromColumnIds"), (dest, "moveToColumnIds")] {
        if !roles
            .iter()
            .any(|r| ctx.rules[*r][k].is_null() || includes(&ctx.rules[*r][k], ctx.column))
        {
            return Err(DENIED);
        }
    }
    Ok(())
}
async fn reorder(
    db: &mut PgConnection,
    column: i32,
    task: i32,
    requested: Option<i64>,
) -> ApiResult<i32> {
    let mut siblings:Vec<(i32,i32,bool)>=sqlx::query_as(r#"SELECT id,"order",coalesce(cardinality(controller_ids),0)=0 FROM tasks WHERE id<>$1 AND column_id=$2 AND parent_task_id IS NULL AND "deletedAt" IS NULL ORDER BY "order",id FOR UPDATE"#)
        .bind(task).bind(column).fetch_all(&mut *db).await?;
    // A drop on the column background sends Number.MAX_SAFE_INTEGER to append.
    let order = requested.unwrap_or(0).clamp(0, siblings.len() as i64) as i32;
    if requested.is_some() {
        let current=sqlx::query_as(r#"SELECT id,"order",coalesce(cardinality(controller_ids),0)=0 FROM tasks WHERE id=$1 AND "deletedAt" IS NULL FOR UPDATE"#).bind(task).fetch_one(&mut *db).await?;
        siblings.insert(order as usize, current);
    }
    persist_orders(db, &siblings).await?;
    Ok(order)
}
async fn persist_orders(db: &mut PgConnection, ordered: &[(i32, i32, bool)]) -> ApiResult<()> {
    let mut ids = vec![];
    let mut orders = vec![];
    for (new, &(id, old, legacy)) in ordered.iter().enumerate() {
        let new = new as i32;
        if old == new {
            continue;
        }
        if legacy {
            sqlx::query(r#"UPDATE tasks t SET "order"=$2,"updatedAt"=now(), controller_ids=ARRAY[p.created_by_id] FROM board_columns c JOIN boards b ON b.id=c.board_id JOIN projects p ON p.id=b.project_id
                WHERE t.id=$1 AND c.id=t.column_id AND t."deletedAt" IS NULL"#).bind(id).bind(new).execute(&mut *db).await?;
        } else {
            ids.push(id);
            orders.push(new);
        }
    }
    if !ids.is_empty() {
        sqlx::query(r#"UPDATE tasks t SET "order"=v.position,"updatedAt"=now() FROM unnest($1::int[],$2::int[]) v(id,position) WHERE t.id=v.id AND t."deletedAt" IS NULL"#)
            .bind(&ids).bind(&orders).execute(db).await?;
    }
    Ok(())
}

#[cfg(test)]
mod order_reference;

pub async fn reparent(
    db: &mut PgConnection,
    ctx: &Context,
    before: &Value,
    state: &mut Value,
    user: i32,
) -> ApiResult<()> {
    let task = id(&before["id"])?;
    let children: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT FROM tasks WHERE parent_task_id=$1 AND "deletedAt" IS NULL)"#,
    )
    .bind(task)
    .fetch_one(&mut *db)
    .await?;
    if children {
        return Err(INVALID);
    }
    let detach = state["parentTaskId"].is_null();
    let parent = id(if detach {
        &before["parentTaskId"]
    } else {
        &state["parentTaskId"]
    })?;
    if parent == task {
        return Err(INVALID);
    }
    let (dest, row) = write::existing(db, parent, user, false).await?;
    if dest.board != ctx.board || (!detach && !row["parentTaskId"].is_null()) {
        return Err(INVALID);
    }
    let (col, order) = if detach {
        check_move(before, user, ctx, &dest)?;
        (
            dest.column,
            reorder(
                db,
                dest.column,
                task,
                Some(row["order"].as_i64().unwrap_or(0) + 1),
            )
            .await?,
        )
    } else {
        if before["parentTaskId"].is_null() {
            reorder(db, ctx.column, task, None).await?;
        }
        (ctx.column, 0)
    };
    sqlx::query(r#"UPDATE tasks SET column_id=$2,"order"=$3 WHERE id=$1"#)
        .bind(task)
        .bind(col)
        .bind(order)
        .execute(db)
        .await?;
    state["columnId"] = json!(col);
    state["order"] = json!(order);
    Ok(())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    column_id: i32,
    order: i64,
}

pub async fn relocate(
    State(app): Db,
    Extension(user): User,
    Path(root): Path<i32>,
    Json(target): Json<Target>,
) -> ApiResult<Json<Value>> {
    let mut tx = app.db.begin().await?;
    // Acquire both project locks in ID order before any task or membership locks.
    let _:Vec<i32>=sqlx::query_scalar(r#"SELECT p.id FROM projects p WHERE p.id IN(SELECT b.project_id FROM boards b JOIN board_columns c ON c.board_id=b.id
        WHERE c.id=$2 OR c.id=(SELECT column_id FROM tasks WHERE id=$1)) ORDER BY p.id FOR NO KEY UPDATE"#).bind(root).bind(target.column_id).fetch_all(&mut *tx).await?;
    let (src, task) = write::existing(&mut tx, root, user.id, false).await?;
    let dest = write::context(&mut tx, target.column_id, user.id, false).await?;
    let cross_board = src.board != dest.board;
    let cross_project = src.project != dest.project;
    let is_child = !task["parentTaskId"].is_null();
    if is_child && cross_board {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Подзадачу можно перемещать только между колонками текущей доски",
        ));
    }
    let tasks = if cross_board {
        hierarchy(&mut tx, root, src.project, false).await?
    } else {
        vec![root]
    };
    let mut states = vec![];
    for &task_id in &tasks {
        let (old, mut state) = write::existing(&mut tx, task_id, user.id, false).await?;
        check_move(&state, user.id, &old, &dest)?;
        if cross_project {
            for k in ["controllerIds", "responsibleIds", "assigneeIds"] {
                members(&mut tx, dest.project, &ids(&state[k])?).await?;
            }
        }
        state["boardId"] = json!(old.board);
        state["projectId"] = json!(old.project);
        states.push(state);
    }
    if !is_child && src.column != dest.column {
        reorder(&mut tx, src.column, root, None).await?;
    }
    let order = if is_child {
        task["order"].as_i64().unwrap_or(0) as i32
    } else {
        reorder(&mut tx, dest.column, root, Some(target.order)).await?
    };
    let first = if cross_project {
        sqlx::query("DELETE FROM task_tags WHERE task_id=ANY($1)")
            .bind(&tasks)
            .execute(&mut *tx)
            .await?;
        write::allocate(&mut tx, dest.project, tasks.len() as i32).await?
    } else {
        0
    };
    let mut events = vec![];
    for (index, (id, prev)) in tasks.iter().zip(states).enumerate() {
        let next_order = if *id == root {
            order
        } else {
            prev["order"].as_i64().unwrap_or(0) as i32
        };
        let num = if cross_project {
            first + index as i32
        } else {
            prev["taskNumber"].as_i64().ok_or(INVALID)? as i32
        };
        sqlx::query(r#"UPDATE tasks SET column_id=$2,"order"=$3,task_number=$4,custom_attribute_values=CASE WHEN $5 THEN '{}' ELSE custom_attribute_values END,
            "updatedAt"=now() WHERE id=$1 AND (column_id<>$2 OR "order"<>$3 OR task_number<>$4 OR $5)"#)
            .bind(id).bind(dest.column).bind(next_order).bind(num).bind(cross_project).execute(&mut *tx).await?;
        let next = json!({"columnId":dest.column,"boardId":dest.board,"projectId":dest.project,"order":next_order,"taskNumber":num});
        let delta = changes(
            &prev,
            &next,
            &["projectId", "boardId", "columnId", "order", "taskNumber"],
        );
        if delta.as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        let root_id = task["parentTaskId"].as_i64().unwrap_or(i64::from(root));
        for (project, direction) in [
            (src.project, "out"),
            (dest.project, if cross_project { "in" } else { "within" }),
        ] {
            if !cross_project && direction == "out" {
                continue;
            }
            events.push(record(&mut tx,Event{project,task:*id,actor:Some(user.id),action:"moved",changes:delta.clone(),metadata:json!({"rootTaskId":root_id,"hierarchySize":tasks.len(),"direction":direction})}).await?);
        }
    }
    let row = write::result(&mut tx, root, &dest).await?;
    if !events.is_empty() {
        planning::invalidate(&mut tx).await?;
    }
    crate::activity::commit_events(tx, &app.realtime, events).await?;
    if cross_board {
        let payload = json!({"task":row,"taskIds":tasks,"fromProjectId":src.project,"toProjectId":dest.project,"fromBoardId":src.board,
            "toBoardId":dest.board,"fromColumnId":src.column,"toColumnId":dest.column,"order":order});
        app.realtime
            .relocated(src.board, dest.board, &tasks, &payload)
            .await;
    } else {
        app.realtime.board(dest.board,"task:moved",&json!({"taskId":root,"taskIds":tasks,"fromColumnId":src.column,"toColumnId":dest.column,"order":order})).await;
    }
    Ok(Json(row))
}
pub async fn delete(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<StatusCode> {
    let mut tx = app.db.begin().await?;
    let (ctx, row) = write::existing(&mut tx, id, user.id, false).await?;
    let tasks = hierarchy(&mut tx, id, ctx.project, false).await?;
    sqlx::query(r#"UPDATE tasks SET "deletedAt"=now() WHERE id=ANY($1)"#)
        .bind(tasks)
        .execute(&mut *tx)
        .await?;
    let event = record(
        &mut tx,
        Event {
            project: ctx.project,
            task: id,
            actor: Some(user.id),
            action: "deleted",
            changes: changes(&row, &Value::Null, &["title", "columnId", "parentTaskId"]),
            metadata: json!({"taskNumber":row["taskNumber"]}),
        },
    )
    .await?;
    planning::invalidate(&mut tx).await?;
    crate::activity::commit_events(tx, &app.realtime, vec![event]).await?;
    app.realtime
        .board(ctx.board, "task:deleted", &json!({"id":id}))
        .await;
    Ok(StatusCode::OK)
}
pub async fn restore(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let mut tx = app.db.begin().await?;
    let (ctx, task) = write::existing(&mut tx, id, user.id, true).await?;
    if ctx.board_archived {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Сначала верните доску из архива",
        ));
    }
    let mut events = vec![];
    if !task["deletedAt"].is_null() {
        if let Some(p) = task["parentTaskId"].as_i64() {
            let archived: bool = sqlx::query_scalar(
                r#"SELECT EXISTS(SELECT FROM tasks WHERE id=$1 AND "deletedAt" IS NOT NULL)"#,
            )
            .bind(p as i32)
            .fetch_one(&mut *tx)
            .await?;
            if archived {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Сначала верните родительскую задачу из архива",
                ));
            }
        }
        let tasks = hierarchy(&mut tx, id, ctx.project, true).await?;
        sqlx::query(r#"UPDATE tasks SET "deletedAt"=NULL WHERE id=ANY($1)"#)
            .bind(tasks)
            .execute(&mut *tx)
            .await?;
        events.push(
            record(
                &mut tx,
                Event {
                    project: ctx.project,
                    task: id,
                    actor: Some(user.id),
                    action: "updated",
                    changes: json!([{"field":"archived","before":true,"after":false}]),
                    metadata: json!({"taskNumber":task["taskNumber"]}),
                },
            )
            .await?,
        );
        planning::invalidate(&mut tx).await?;
    }
    let row = write::result(&mut tx, id, &ctx).await?;
    let restored = !events.is_empty();
    crate::activity::commit_events(tx, &app.realtime, events).await?;
    if restored {
        app.realtime.board(ctx.board, "task:created", &row).await;
    }
    Ok((StatusCode::CREATED, Json(row)))
}
