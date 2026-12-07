//! tasks/tests/tasks-date-order.integration.spec.ts at b03509c.
mod history;
mod roles;
use super::events::BoardEvents;
use super::*;
const SETUP: &str = include_str!("dates.sql");
const OWNER: &str = "qa.date-owner.token";
const MEMBER: &str = "qa.date-outsider.token";
const SECOND: &str = "qa.date-second.token";
const TASK: &str = "/tasks/1";
const ROOT: &str = "/columns/1/tasks";
const CHILD: &str = "/tasks/1/subtasks";
const ORDER_ERROR: &str = "Требуемое время готовности не может быть раньше даты начала работ";

async fn write(
    t: &Case,
    user: &str,
    method: Method,
    path: &str,
    body: Value,
    status: u16,
) -> Result<Value> {
    t.request(Some(user), method, path, Some(&body), status)
        .await
}
async fn patch(t: &Case, user: &str, body: Value, status: u16) -> Result<Value> {
    write(t, user, Method::PUT, TASK, body, status).await
}
async fn task(t: &Case, id: i64) -> Result<Value> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(t) FROM tasks t WHERE id=$1")
            .bind(id)
            .fetch_one(&t.db)
            .await?,
    )
}
async fn count(t: &Case) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM activity_events WHERE project_id=1")
            .fetch_one(&t.db)
            .await?,
    )
}
async fn member(t: &Case, id: i32) -> Result<()> {
    sqlx::query(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,$1,now(),now())"#).bind(id).execute(&t.db).await?;
    Ok(())
}
async fn executor(t: &Case, id: i32) -> Result<()> {
    member(t, id).await?;
    sqlx::query(r#"INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(1,$1,now(),now())"#).bind(id).execute(&t.db).await?;
    Ok(())
}
async fn rules(t: &Case, value: Value) -> Result<()> {
    sqlx::query("UPDATE projects SET task_permissions=$1 WHERE id=1")
        .bind(value)
        .execute(&t.db)
        .await?;
    Ok(())
}
fn event_count(events: &[Value], name: &str) -> usize {
    events.iter().filter(|v| v[0] == name).count()
}
fn instant(value: &Value) -> chrono::DateTime<chrono::FixedOffset> {
    value.as_str().unwrap().parse().unwrap()
}
async fn event_fields(t: &Case, id: i32) -> Result<Vec<String>> {
    let changes: Vec<Value> = sqlx::query_scalar(
        "SELECT changes FROM activity_events WHERE project_id=1 AND entity_id=$1 ORDER BY id",
    )
    .bind(id.to_string())
    .fetch_all(&t.db)
    .await?;
    Ok(changes
        .iter()
        .flat_map(|arr| arr.as_array().unwrap())
        .map(|v| v["field"].as_str().unwrap().to_owned())
        .collect())
}

reference_test!(atomic_attributes, SETUP, |t| {
    t.sql(r#"UPDATE projects SET task_attribute_definitions='[{"id":"text","name":"Описание","type":"text"},{"id":"flag","name":"Проверено","type":"boolean"},{"id":"count","name":"Количество","type":"number"}]';
        UPDATE tasks SET custom_attribute_values='{"text":"Сохранить","flag":true,"count":5}'"#).await?;
    let toggle = |v| json!({"customAttributeChanges":{"flag":v}});
    tokio::try_join!(
        patch(t, OWNER, toggle(false), 200),
        patch(t, OWNER, json!({"customAttributeChanges":{"count":0}}), 200)
    )?;
    assert_eq!(
        task(t, 1).await?["custom_attribute_values"],
        json!({"text":"Сохранить","flag":false,"count":0})
    );
    patch(
        t,
        OWNER,
        json!({"customAttributeChanges":{"text":null}}),
        200,
    )
    .await?;
    assert_eq!(
        task(t, 1).await?["custom_attribute_values"],
        json!({"text":null,"flag":false,"count":0})
    );
    for bad in [
        json!({"customAttributeChanges":{"missing":"x"}}),
        json!({"customAttributeChanges":{"count":"x"}}),
        json!({"customAttributeChanges":{"flag":true},"customAttributeValues":{}}),
    ] {
        patch(t, OWNER, bad, 400).await?;
    }
    executor(t, 3).await?;
    rules(t, json!({"assignee":{"canEditAttributes":false}})).await?;
    patch(t, SECOND, toggle(true), 403).await?;
    t.sql("UPDATE projects SET attributes_owner_only=false")
        .await?;
    patch(t, SECOND, toggle(true), 403).await?;
    rules(t, json!({"assignee":{"canEditAttributes":true}})).await?;
    patch(t, SECOND, toggle(true), 200).await?;
    patch(
        t,
        SECOND,
        json!({"customAttributeChanges":{"flag":false},"title":"Нет прав"}),
        403,
    )
    .await?;
    assert_eq!(
        task(t, 1).await?["custom_attribute_values"],
        json!({"text":null,"flag":true,"count":0})
    );
});
reference_test!(default_member_edits_attributes_and_moves, SETUP, |t| {
    member(t, 2).await?;
    t.sql(r#"UPDATE projects SET task_attribute_definitions='[{"id":"reviewed","name":"Проверено","type":"boolean"}]';
        INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Next',1,now(),now())"#).await?;
    patch(
        t,
        MEMBER,
        json!({"priority":"high","customAttributeChanges":{"reviewed":true}}),
        200,
    )
    .await?;
    write(
        t,
        MEMBER,
        Method::PATCH,
        "/tasks/1/move",
        json!({"columnId":2,"order":0}),
        200,
    )
    .await?;
    let row = task(t, 1).await?;
    assert_eq!(row["priority"], "high");
    assert_eq!(row["custom_attribute_values"], json!({"reviewed":true}));
    assert_eq!(row["column_id"], 2);
});
reference_test!(executor_attributes_without_management, SETUP, |t| {
    executor(t, 2).await?;
    rules(
        t,
        json!({"assignee":{"canEditAttributes":true},"responsible":{"canEditAttributes":true}}),
    )
    .await?;
    t.sql(r#"UPDATE projects SET task_attribute_definitions='[{"id":"reviewed","name":"Проверено","type":"boolean"}]'"#).await?;
    patch(t,MEMBER,json!({"customAttributeValues":{"reviewed":true},"description":"<p>Member description</p>"}),200).await?;
    assert_eq!(
        task(t, 1).await?["custom_attribute_values"],
        json!({"reviewed":true})
    );
    patch(
        t,
        MEMBER,
        json!({"customAttributeValues":{"reviewed":"invalid boolean"}}),
        400,
    )
    .await?;
    patch(
        t,
        MEMBER,
        json!({"customAttributeValues":{},"title":"Unauthorized title"}),
        403,
    )
    .await?;
    patch(
        t,
        MEMBER,
        json!({"customAttributeValues":{},"controllerIds":[2]}),
        403,
    )
    .await?;
    let row = task(t, 1).await?;
    assert_eq!(row["title"], "Existing task");
    assert_eq!(row["controller_ids"], json!([1]));
    rules(t, json!({"assignee":{"canEditAttributes":false}})).await?;
    patch(t, MEMBER, json!({"customAttributeValues":{}}), 403).await?;
});
reference_test!(attributes_require_project_access, SETUP, |t| {
    rules(
        t,
        json!({"assignee":{"canEditAttributes":true},"responsible":{"canEditAttributes":true}}),
    )
    .await?;
    patch(t, MEMBER, json!({"customAttributeValues":{}}), 404).await?;
    patch(t, MEMBER, json!({"priority":"high"}), 404).await?;
});
reference_test!(author_controls_new_tasks_and_subtasks, SETUP, |t| {
    assert_eq!(task(t, 1).await?["controller_ids"], json!([1]));
    for path in [ROOT, CHILD] {
        let r = write(
            t,
            OWNER,
            Method::POST,
            path,
            json!({"title":"Controlled task"}),
            201,
        )
        .await?;
        assert_eq!(r["controllerIds"], json!([1]));
    }
});

macro_rules! controllers {
    ($name:ident,$input:expr)=>{reference_test!($name,SETUP,|t|{
        patch(t,OWNER,json!({"controllerIds":$input}),400).await?;
        assert_eq!(task(t,1).await?["controller_ids"],json!([1]));
    });};
}
controllers!(empty_controllers, json!([]));
controllers!(null_controllers, Value::Null);
controllers!(zero_controller, json!([0]));
controllers!(duplicate_controller, json!([1, 1]));
reference_test!(
    controller_changes_require_permission_and_membership,
    SETUP,
    |t| {
        patch(t, OWNER, json!({"controllerIds":[2]}), 400).await?;
        executor(t, 3).await?;
        rules(t, json!({"assignee":{"canEditAttributes":false}})).await?;
        patch(t, SECOND, json!({"controllerIds":[3]}), 403).await?;
        assert_eq!(task(t, 1).await?["controller_ids"], json!([1]));
    }
);

macro_rules! link {
    ($name:ident,$kind:literal)=>{reference_test!($name,SETUP,|t|{
        let entity=json!({"type":$kind,"id":12,"name":"Selected production","designation":"QA-12"});
        for path in [ROOT,CHILD]{
            let created=write(t,OWNER,Method::POST,path,json!({"title":"Linked task","linkedEntity":entity}),201).await?;
            let id=created["id"].as_i64().unwrap();
            assert_eq!(task(t,id).await?["linked_entity"],entity);
            assert_eq!(t.request(Some(OWNER),Method::GET,&format!("/tasks/{id}"),None,200).await?["linkedEntity"],entity);
        }
        patch(t,OWNER,json!({"linkedEntity":entity}),200).await?;
        let mut next=entity; next["id"]=json!(13);next["name"]=json!("Replacement");
        patch(t,OWNER,json!({"linkedEntity":next}),200).await?;
        patch(t,OWNER,json!({"priority":"high"}),200).await?;
        assert_eq!(task(t,1).await?["linked_entity"],next);
        patch(t,OWNER,json!({"linkedEntity":null}),200).await?;
        let row=task(t,1).await?;assert!(row["linked_entity"].is_null());assert_eq!(row["title"],"Existing task");
        let changes:Value=sqlx::query_scalar("SELECT changes FROM activity_events WHERE entity_id='1' ORDER BY id DESC LIMIT 1").fetch_one(&t.db).await?;
        assert_eq!(changes,json!([{"field":"linkedEntity","before":next,"after":null}]));
    });};
}
link!(link_product, "product");
link!(link_cbed, "cbed");
link!(link_detal, "detal");

macro_rules! invalid_field {
    ($name:ident,$key:literal,$value:expr,$column:literal)=>{reference_test!($name,SETUP,|t|{
        let socket=BoardEvents::listen(t,OWNER,1).await?;
        patch(t,OWNER,json!({$key:$value}),400).await?;
        assert_eq!(task(t,1).await?.get($column),Some(&Value::Null));
        assert_eq!(event_count(&socket.events().await?,"task:updated"),0);
    });};
}
invalid_field!(
    invalid_link_type,
    "linkedEntity",
    json!({"type":"material","id":1,"name":"Invalid","designation":""}),
    "linked_entity"
);
invalid_field!(
    zero_link_id,
    "linkedEntity",
    json!({"type":"product","id":0,"name":"Invalid","designation":""}),
    "linked_entity"
);
invalid_field!(
    string_link_id,
    "linkedEntity",
    json!({"type":"cbed","id":"1","name":"Invalid","designation":""}),
    "linked_entity"
);
invalid_field!(
    empty_link_name,
    "linkedEntity",
    json!({"type":"detal","id":1,"name":"","designation":""}),
    "linked_entity"
);
invalid_field!(
    long_link_name,
    "linkedEntity",
    json!({"type":"detal","id":1,"name":"x".repeat(513),"designation":""}),
    "linked_entity"
);
invalid_field!(array_link, "linkedEntity", json!([]), "linked_entity");
invalid_field!(string_link, "linkedEntity", "invalid", "linked_entity");
invalid_field!(negative_norm, "timeNormMinutes", -1, "time_norm_minutes");
invalid_field!(zero_norm, "timeNormMinutes", 0, "time_norm_minutes");
invalid_field!(fractional_norm, "timeNormMinutes", 1.5, "time_norm_minutes");
invalid_field!(
    oversized_norm,
    "timeNormMinutes",
    2147483648_i64,
    "time_norm_minutes"
);
invalid_field!(string_norm, "timeNormMinutes", "90", "time_norm_minutes");

macro_rules! protected {
    ($name:ident,$role:literal,$fields:expr)=>{reference_test!($name,SETUP,|t|{
        rules(t,json!({$role:{"canEditAttributes":false}})).await?;
        let mut body=$fields;
        body["description"]=json!("<p>Must not be saved</p>");
        if $role=="assignee"{executor(t,2).await?;body["startDate"]=json!("2026-10-12T00:00:00Z")}else{member(t,2).await?}
        let before=task(t,1).await?;
        let socket=BoardEvents::listen(t,OWNER,1).await?;
        patch(t,MEMBER,body,403).await?;
        assert_eq!(task(t,1).await?,before);assert_eq!(count(t).await?,0);assert_eq!(event_count(&socket.events().await?,"task:updated"),0);
    });};
}
protected!(assignee_title, "assignee", json!({"title":"Other title"}));
protected!(assignee_priority, "assignee", json!({"priority":"high"}));
protected!(
    assignee_due,
    "assignee",
    json!({"dueDate":"2026-10-23T00:00:00Z"})
);
protected!(assignee_assignments, "assignee", json!({"assigneeIds":[]}));
protected!(assignee_tags, "assignee", json!({"tagIds":[]}));
protected!(
    assignee_approval,
    "assignee",
    json!({"approvalStatus":"yes"})
);
protected!(
    assignee_attributes,
    "assignee",
    json!({"customAttributeValues":{}})
);
protected!(
    assignee_link,
    "assignee",
    json!({"linkedEntity":{"type":"product","id":1,"name":"Product","designation":""}})
);
protected!(
    assignee_clear_link,
    "assignee",
    json!({"linkedEntity":null})
);
protected!(assignee_parent, "assignee", json!({"parentTaskId":null}));
protected!(member_title, "otherMember", json!({"title":"Other title"}));
protected!(
    member_start,
    "otherMember",
    json!({"startDate":"2026-10-12T00:00:00Z"})
);
protected!(
    member_due,
    "otherMember",
    json!({"dueDate":"2026-10-23T00:00:00Z"})
);

macro_rules! reversed {
    ($name:ident,$path:ident)=>{reference_test!($name,SETUP,|t|{
        let socket=BoardEvents::listen(t,OWNER,1).await?;
        let r=write(t,OWNER,Method::POST,$path,json!({"title":"Invalid task","startDate":"2026-10-12T00:00:00Z","dueDate":"2026-10-11T00:00:00Z"}),400).await?;
        assert_eq!(r["message"],ORDER_ERROR);
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM tasks WHERE column_id=1").fetch_one(&t.db).await?,1);
        assert_eq!(sqlx::query_scalar::<_,i32>("SELECT task_counter FROM projects WHERE id=1").fetch_one(&t.db).await?,1);
        assert_eq!(task(t,1).await?["order"],0);assert_eq!(count(t).await?,0);
        let events=socket.events().await?;assert_eq!(event_count(&events,"task:created"),0);assert_eq!(event_count(&events,"task:updated"),0);
    });};
}
reversed!(reversed_root, ROOT);
reversed!(reversed_child, CHILD);
macro_rules! invalid_patch {
    ($name:ident,$dates:expr) => {
        reference_test!($name, SETUP, |t| {
            let before = task(t, 1).await?;
            let socket = BoardEvents::listen(t, OWNER, 1).await?;
            let mut body = $dates;
            body["title"] = json!("Must not be saved");
            assert_eq!(patch(t, OWNER, body, 400).await?["message"], ORDER_ERROR);
            let row = task(t, 1).await?;
            assert_eq!(row["title"], "Existing task");
            assert_eq!(
                instant(&row["start_date"])
                    .to_utc()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "2026-10-10T00:00:00.000Z"
            );
            assert_eq!(
                instant(&row["due_date"])
                    .to_utc()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "2026-10-20T00:00:00.000Z"
            );
            assert_eq!(row["updatedAt"], before["updatedAt"]);
            assert_eq!(count(t).await?, 0);
            assert_eq!(event_count(&socket.events().await?, "task:updated"), 0);
        });
    };
}
invalid_patch!(
    reversed_due_update,
    json!({"dueDate":"2026-10-09T00:00:00Z"})
);
invalid_patch!(
    reversed_pair_update,
    json!({"startDate":"2026-10-14T00:00:00Z","dueDate":"2026-10-13T00:00:00Z"})
);
macro_rules! equal_dates {
    ($name:ident,$path:ident,$parent:expr,$events:literal)=>{reference_test!($name,SETUP,|t|{
        let socket=BoardEvents::listen(t,OWNER,1).await?;
        let r=write(t,OWNER,Method::POST,$path,json!({"title":"Same day task","startDate":"2026-10-12T00:00:00+03:00","dueDate":"2026-10-11T21:00:00Z"}),201).await?;
        let saved=task(t,r["id"].as_i64().unwrap()).await?;
        assert_eq!(instant(&saved["start_date"]),instant(&saved["due_date"]));assert_eq!(saved["parent_task_id"],$parent);
        assert_eq!(count(t).await?,$events);assert_eq!(event_count(&socket.events().await?,"task:created"),1);
    });};
}
equal_dates!(equal_root_dates, ROOT, Value::Null, 1);
equal_dates!(equal_child_dates, CHILD, json!(1), 2);
macro_rules! default_dates {
    ($name:ident,$path:ident)=>{reference_test!($name,SETUP,|t|{
        let r=write(t,OWNER,Method::POST,$path,json!({"title":"Default dates"}),201).await?;
        let saved=task(t,r["id"].as_i64().unwrap()).await?;assert_eq!(instant(&saved["start_date"]),instant(&saved["due_date"]));
    });};
}
default_dates!(default_root_dates, ROOT);
default_dates!(default_child_dates, CHILD);
reference_test!(whole_range_forward, SETUP, |t| {
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    patch(
        t,
        OWNER,
        json!({"startDate":"2026-10-21T00:00:00Z","dueDate":"2026-10-21T00:00:00Z"}),
        200,
    )
    .await?;
    let row = task(t, 1).await?;
    assert_eq!(instant(&row["start_date"]), instant(&row["due_date"]));
    assert_eq!(count(t).await?, 1);
    assert_eq!(event_fields(t, 1).await?, ["dueDate", "startDate"]);
    assert_eq!(event_count(&socket.events().await?, "task:updated"), 1);
});
reference_test!(historical_dates_allow_unrelated_edits, SETUP, |t| {
    t.sql("UPDATE tasks SET due_date='2026-10-09T00:00:00Z'")
        .await?;
    patch(t, OWNER, json!({"title":"Unrelated edit"}), 200).await?;
    let row = task(t, 1).await?;
    assert_eq!(row["title"], "Unrelated edit");
    assert_eq!(
        instant(&row["due_date"])
            .to_utc()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "2026-10-09T00:00:00.000Z"
    );
    patch(t, OWNER, json!({"dueDate":"2026-10-10T00:00:00Z"}), 200).await?;
});
reference_test!(access_before_date_validation, SETUP, |t| {
    let socket = BoardEvents::listen(t, OWNER, 1).await?;
    patch(t, MEMBER, json!({"dueDate":"2026-10-01"}), 404).await?;
    patch(t, OWNER, json!({"dueDate":"not-a-date"}), 400).await?;
    assert_eq!(event_count(&socket.events().await?, "task:updated"), 0);
});
reference_test!(responsible_membership_and_archives, SETUP, |t| {
    patch(t, OWNER, json!({"responsibleIds":[2]}), 400).await?;
    executor(t, 2).await?;
    patch(t, OWNER, json!({"responsibleIds":[2,2]}), 400).await?;
    t.sql("UPDATE users SET ban=true WHERE id=2").await?;
    patch(t, OWNER, json!({"responsibleIds":[2]}), 400).await?;
    t.sql("UPDATE users SET ban=false WHERE id=2").await?;
    assert_eq!(task(t, 1).await?["responsible_ids"], json!([]));
});
macro_rules! move_status {
    ($name:ident,$status:expr)=>{reference_test!($name,SETUP,|t|{
        executor(t,2).await?;
        sqlx::query(r#"INSERT INTO board_columns(title,board_id,status,"createdAt","updatedAt") VALUES('Target',1,$1,now(),now())"#)
            .bind($status).execute(&t.db).await?;
        write(t,MEMBER,Method::PATCH,"/tasks/1/move",json!({"columnId":2,"order":0}),200).await?;
        assert_eq!(task(t,1).await?["column_id"],2);
    });};
}
move_status!(move_unset, None::<&str>);
move_status!(move_queued, Some("queued"));
move_status!(move_in_progress, Some("in_progress"));
move_status!(move_completed, Some("completed"));
move_status!(move_archived, Some("archived"));
