//! boards/tests/archive.integration.spec.ts.
use super::*;
const SETUP: &str = include_str!("archive.sql");
const OWNER: &str = "qa.archive-owner.token";
const OUTSIDER: &str = "qa.archive-outsider.token";
const BOARDS: &str = "/projects/1/boards";
const BOARD: &str = "/boards/1";
const ROOT: &str = "/tasks/1";
const CHILD: &str = "/tasks/2";

async fn get(t: &Case, path: &str) -> Result<Value> {
    t.request(Some(OWNER), Method::GET, path, None, 200).await
}
async fn list(t: &Case, col: i32, query: &str) -> Result<Value> {
    get(t, &format!("/columns/{col}/tasks?{query}")).await
}
async fn delete(t: &Case, path: &str) -> Result<()> {
    t.request(Some(OWNER), Method::DELETE, path, None, 200)
        .await?;
    Ok(())
}
async fn restore(t: &Case, path: &str, status: u16) -> Result<()> {
    t.request(
        Some(OWNER),
        Method::POST,
        &format!("{path}/restore"),
        None,
        status,
    )
    .await?;
    Ok(())
}
fn ids(data: &Value) -> Vec<i64> {
    data.as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}
async fn active_task(t: &Case, id: i32) -> Result<Option<Value>> {
    Ok(
        sqlx::query_scalar(
            r#"SELECT to_jsonb(t) FROM tasks t WHERE id=$1 AND "deletedAt" IS NULL"#,
        )
        .bind(id)
        .fetch_optional(&t.db)
        .await?,
    )
}
async fn active_board(t: &Case, id: i32) -> Result<Option<Value>> {
    Ok(sqlx::query_scalar(
        r#"SELECT to_jsonb(b) FROM boards b WHERE id=$1 AND "deletedAt" IS NULL"#,
    )
    .bind(id)
    .fetch_optional(&t.db)
    .await?)
}

macro_rules! bounds {($name:ident,$field:literal,$column:literal)=>{reference_test!($name,SETUP,|t|{
    t.sql(&format!(r#"UPDATE tasks SET {col}='2026-09-30T21:00:00.000Z' WHERE id=1;
        UPDATE tasks SET column_id=1,{col}='2026-10-01T20:59:59.999Z' WHERE id=2;
        INSERT INTO tasks(title,task_number,column_id,created_by_id,{col},"order","createdAt","updatedAt") VALUES
        ('Outside period',10,1,1,'2026-09-30T20:59:59.999Z',0,now(),now()),('Outside period',11,1,1,'2026-10-01T21:00:00.000Z',0,now(),now())"#,col=$column)).await?;
    let q=format!("{f}From=2026-09-30T21:00:00.000Z&{f}To=2026-10-01T20:59:59.999Z&limit=1&includeSubtasks=true&flatSubtasks=true",f=$field);
    let first=list(t,1,&q).await?;let second=list(t,1,&format!("{q}&offset=1")).await?;
    assert_eq!(first["total"],2);assert_eq!(first["rootTotal"],1);assert_eq!(first["hasMore"],true);assert_eq!(ids(&first["items"]),[1]);
    assert_eq!(second["total"],2);assert_eq!(second["hasMore"],false);assert_eq!(ids(&second["items"]),[2]);
});};}
bounds!(start_bounds, "startDate", "start_date");
bounds!(due_bounds, "dueDate", "due_date");
reference_test!(open_ended_period_and_empty_dates, SETUP, |t| {
    t.sql("UPDATE tasks SET column_id=1,due_date='2026-10-01T12:00:00Z' WHERE id=2")
        .await?;
    let base = "includeSubtasks=true&flatSubtasks=true&limit=10";
    for date in [
        "dueDateFrom=2026-10-01T00:00:00Z",
        "dueDateTo=2026-10-01T23:59:59.999Z",
    ] {
        let r = list(t, 1, &format!("{base}&{date}")).await?;
        assert_eq!(r["total"], 1);
        assert_eq!(r["items"][0]["id"], 2);
    }
    assert_eq!(list(t, 1, base).await?["total"], 2);
});
reference_test!(all_filters_match_same_task, SETUP, |t| {
    t.sql(
        "UPDATE tasks SET start_date='2026-10-01',due_date='2026-10-05',priority='high' WHERE id=1",
    )
    .await?;
    let base = "startDateFrom=2026-10-01T00:00:00Z&startDateTo=2026-10-01T23:59:59.999Z&creatorIds=1&assigneeIds=1&priorities=high&tagIds=1&search=Root&limit=10";
    let filter = |day| {
        format!("{base}&dueDateFrom=2026-10-{day}T00:00:00Z&dueDateTo=2026-10-{day}T23:59:59.999Z")
    };
    let matching = list(t, 1, &filter("05")).await?;
    assert_eq!(matching["total"], 1);
    assert_eq!(matching["items"][0]["id"], 1);
    assert_eq!(list(t, 1, &filter("06")).await?["total"], 0);
});
reference_test!(parent_dates_do_not_replace_child_dates, SETUP, |t| {
    t.sql("UPDATE tasks SET start_date='2026-10-01',due_date='2026-10-10' WHERE id=1;UPDATE tasks SET start_date='2026-10-02',due_date='2026-10-05' WHERE id=2").await?;
    for id in [1, 2] {
        assert_eq!(list(t,id,"startDateTo=2026-10-01T23:59:59.999Z&dueDateTo=2026-10-05T23:59:59.999Z&includeSubtasks=true&flatSubtasks=true&limit=10").await?["total"],0);
    }
});
reference_test!(archived_board_dates_and_access, SETUP, |t| {
    t.sql("UPDATE tasks SET start_date='2026-10-01',due_date='2026-10-05' WHERE id=2")
        .await?;
    delete(t, BOARD).await?;
    let q = "archive=archived&startDateFrom=2026-10-01T00:00:00Z&dueDateTo=2026-10-05T23:59:59.999Z&limit=10";
    let r = list(t, 2, q).await?;
    assert_eq!(r["total"], 1);
    assert_eq!(r["items"][0]["id"], 2);
    t.request(
        Some(OUTSIDER),
        Method::GET,
        &format!("/columns/2/tasks?{q}"),
        None,
        404,
    )
    .await?;
});
macro_rules! invalid_range {
    ($name:ident,$field:literal) => {
        reference_test!($name, SETUP, |t| {
            for q in [
                format!(
                    "{f}From=2026-10-02T00:00:00Z&{f}To=2026-10-01T00:00:00Z",
                    f = $field
                ),
                format!("{}From=2026-02-30", $field),
            ] {
                t.request(
                    Some(OWNER),
                    Method::GET,
                    &format!("/columns/1/tasks?{q}"),
                    None,
                    400,
                )
                .await?;
            }
        });
    };
}
invalid_range!(invalid_start_range, "startDate");
invalid_range!(invalid_due_range, "dueDate");
reference_test!(archive_preserves_contents_and_relations, SETUP, |t| {
    delete(t, ROOT).await?;
    assert!(active_task(t, 1).await?.is_none());
    assert!(active_task(t, 2).await?.is_none());
    let card = get(t, ROOT).await?;
    assert_eq!(card["id"], 1);
    assert_eq!(card["description"], "<p>Original text</p>");
    assert_eq!(card["customAttributeValues"], json!({"score":123}));
    assert_eq!(card["columnId"], 1);
    assert_eq!(ids(&card["subtasks"]), [2]);
    for k in ["assignees", "tags", "attachments"] {
        assert_eq!(card[k].as_array().unwrap().len(), 1);
    }
});
reference_test!(archived_subtask_before_pagination, SETUP, |t| {
    delete(t, CHILD).await?;
    assert_eq!(
        list(t, 2, "archive=active&limit=1&flatSubtasks=true").await?["total"],
        0
    );
    let r = list(t, 2, "archive=archived&limit=1").await?;
    assert_eq!(r["total"], 1);
    assert_eq!(r["items"][0]["id"], 2);
});

reference_test!(project_archive_keeps_original_locations, SETUP, |t| {
    let catalog = "/projects/1/archived-task-columns";
    assert_eq!(ids(&get(t, catalog).await?), [1]);
    delete(t, CHILD).await?;
    let columns = get(t, catalog).await?;
    assert_eq!(ids(&columns), [1, 2]);
    assert_eq!(columns[1]["boardArchived"], false);
    assert_eq!(columns[1]["boardTitle"], "Original board");
    assert_eq!(
        ids(&list(t, 2, "archive=archived&limit=10").await?["items"]),
        [2]
    );
    restore(t, CHILD, 201).await?;
    assert_eq!(ids(&get(t, catalog).await?), [1]);
    restore(t, "/tasks/3", 201).await?;
    assert!(get(t, catalog).await?.as_array().unwrap().is_empty());
    delete(t, BOARD).await?;
    let columns = get(t, catalog).await?;
    assert_eq!(ids(&columns), [1, 2]);
    assert!(
        columns
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["boardArchived"] == true)
    );
    t.request(Some(OUTSIDER), Method::GET, catalog, None, 404)
        .await?;
});
reference_test!(archived_author_and_search, SETUP, |t| {
    delete(t, ROOT).await?;
    let r = list(t, 1, "archive=archived&limit=1&creatorIds=1&search=Root").await?;
    assert_eq!(r["total"], 1);
    assert_eq!(r["items"][0]["id"], 1);
});
reference_test!(restore_task_numbers_and_columns, SETUP, |t| {
    delete(t, ROOT).await?;
    restore(t, ROOT, 201).await?;
    let root = active_task(t, 1).await?.unwrap();
    let child = active_task(t, 2).await?.unwrap();
    assert_eq!(root["task_number"], 1);
    assert_eq!(root["column_id"], 1);
    assert_eq!(root["order"], 7);
    assert_eq!(child["task_number"], 2);
    assert_eq!(child["parent_task_id"], 1);
    assert_eq!(child["column_id"], 2);
    assert_eq!(child["order"], 9);
});
reference_test!(archived_board_keeps_original_columns, SETUP, |t| {
    delete(t, BOARD).await?;
    assert!(active_board(t, 1).await?.is_none());
    for id in [1, 2] {
        assert!(active_task(t, id).await?.is_none());
    }
    let r = get(t, "/projects/1/boards?archive=archived&limit=10").await?;
    assert_eq!(r["total"], 1);
    assert_eq!(r["items"][0]["id"], 1);
    assert_eq!(r["items"][0]["tasksCount"], 2);
    assert_eq!(get(t, BOARD).await?["columns"].as_array().unwrap().len(), 2);
    assert_eq!(list(t, 1, "archive=archived&limit=10").await?["total"], 2);
});
reference_test!(restore_previously_archived_tasks, SETUP, |t| {
    delete(t, BOARD).await?;
    restore(t, BOARD, 201).await?;
    assert!(active_board(t, 1).await?.is_some());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            r#"SELECT count(*) FROM tasks WHERE column_id IN (1,2) AND "deletedAt" IS NULL"#
        )
        .fetch_one(&t.db)
        .await?,
        3
    );
    let child = active_task(t, 2).await?.unwrap();
    assert_eq!(child["parent_task_id"], 1);
    assert_eq!(child["column_id"], 2);
});
reference_test!(repeat_board_restore, SETUP, |t| {
    delete(t, BOARD).await?;
    restore(t, BOARD, 201).await?;
    delete(t, CHILD).await?;
    restore(t, BOARD, 201).await?;
    assert!(active_task(t, 2).await?.is_none());
});
reference_test!(repeat_task_restore, SETUP, |t| {
    delete(t, ROOT).await?;
    restore(t, ROOT, 201).await?;
    delete(t, CHILD).await?;
    let count =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_events").fetch_one(&t.db);
    let before = count().await?;
    restore(t, ROOT, 201).await?;
    assert_eq!(count().await?, before);
    assert!(active_task(t, 2).await?.is_none());
});
reference_test!(archived_ancestor_prevents_restore, SETUP, |t| {
    delete(t, ROOT).await?;
    restore(t, CHILD, 400).await?;
    delete(t, BOARD).await?;
    restore(t, ROOT, 400).await?;
});
reference_test!(outsider_cannot_read_or_restore, SETUP, |t| {
    delete(t, BOARD).await?;
    for (method, path) in [
        (Method::GET, "/projects/1/boards?archive=archived"),
        (Method::GET, ROOT),
        (Method::POST, "/boards/1/restore"),
        (Method::POST, "/tasks/1/restore"),
    ] {
        t.request(Some(OUTSIDER), method, path, None, 404).await?;
    }
});
reference_test!(archived_records_cannot_be_edited, SETUP, |t| {
    delete(t, BOARD).await?;
    for path in [BOARD, ROOT] {
        t.request(
            Some(OWNER),
            Method::PUT,
            path,
            Some(&json!({"title":"Changed"})),
            404,
        )
        .await?;
    }
});
reference_test!(live_column_titles_and_project_access, SETUP, |t| {
    t.sql(r#"INSERT INTO board_columns(board_id,title,"createdAt","updatedAt","deletedAt") VALUES(1,'Archived column',now(),now(),now())"#).await?;
    let plain = get(t, BOARDS).await?;
    let cols = get(t, "/projects/1/boards?includeColumnTitles=true").await?;
    for (id, title) in [(1, "First"), (2, "Second")] {
        assert!(
            plain[0]["columns"]
                .as_array()
                .unwrap()
                .contains(&json!({"id":id}))
        );
        assert!(
            cols[0]["columns"]
                .as_array()
                .unwrap()
                .contains(&json!({"id":id,"title":title}))
        );
    }
    assert_eq!(cols[0]["columns"].as_array().unwrap().len(), 2);
    t.request(
        Some(OUTSIDER),
        Method::GET,
        "/projects/1/boards?includeColumnTitles=true",
        None,
        404,
    )
    .await?;
});
reference_test!(unknown_archive_filter, SETUP, |t| {
    for path in [
        "/projects/1/boards?archive=all",
        "/columns/1/tasks?archive=all",
    ] {
        t.request(Some(OWNER), Method::GET, path, None, 400).await?;
    }
});
reference_test!(archive_rollback_on_task_failure, SETUP, |t| {
    t.sql(r#"CREATE FUNCTION fail_archive() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test rollback'; END $$;
      CREATE TRIGGER fail_archive BEFORE UPDATE OF "deletedAt" ON tasks FOR EACH ROW EXECUTE FUNCTION fail_archive()"#).await?;
    let response = t
        .request(Some(OWNER), Method::DELETE, BOARD, None, 500)
        .await?;
    assert_eq!(response["message"], "Ошибка при удалении доски");
    assert!(active_board(t, 1).await?.is_some());
    assert!(active_task(t, 1).await?.is_some());
});

async fn add_member(t: &Case, id: i32) -> Result<()> {
    sqlx::query(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,$1,now(),now())"#).bind(id).execute(&t.db).await?;
    Ok(())
}
async fn banned(t: &Case, name: &str, number: &str) -> Result<i32> {
    let id=sqlx::query_scalar(r#"INSERT INTO users(initial,login,service_number,ban,"createdAt","updatedAt") VALUES($1,$1,$2,true,now(),now()) RETURNING id"#)
        .bind(name).bind(number).fetch_one(&t.db).await?;
    add_member(t, id).await?;
    Ok(id)
}
async fn update(t: &Case, body: Value, status: u16) -> Result<Value> {
    t.request(Some(OWNER), Method::PUT, BOARD, Some(&body), status)
        .await
}
async fn create(t: &Case, body: Value, status: u16) -> Result<Value> {
    t.request(Some(OWNER), Method::POST, BOARDS, Some(&body), status)
        .await
}
reference_test!(new_board_includes_all_active_members, SETUP, |t| {
    add_member(t, 2).await?;
    t.sql("UPDATE boards SET members_ids='[1]'::jsonb").await?;
    banned(t, "Archived", "board-archived-1").await?;
    let r = create(t, json!({"title":"All project","sourceBoardId":1}), 201).await?;
    let id = r["id"].as_i64().unwrap() as i32;
    for people in [
        &r["membersIds"],
        &active_board(t, id).await?.unwrap()["members_ids"],
    ] {
        let mut ids: Vec<_> = people
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, [1, 2]);
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM board_columns WHERE board_id=$1")
            .bind(id)
            .fetch_one(&t.db)
            .await?,
        2
    );
});
reference_test!(roster_subset_and_empty_selection, SETUP, |t| {
    add_member(t, 2).await?;
    update(t, json!({"membersIds":[1]}), 200).await?;
    assert_eq!(
        t.request(Some(OUTSIDER), Method::GET, BOARD, None, 200)
            .await?["membersIds"],
        json!([1])
    );
    update(t, json!({"membersIds":[]}), 200).await?;
    assert_eq!(active_board(t, 1).await?.unwrap()["members_ids"], json!([]));
    update(t, json!({"title":"Rename only"}), 200).await?;
    assert_eq!(active_board(t, 1).await?.unwrap()["members_ids"], json!([]));
});
reference_test!(legacy_roster_inheritance, SETUP, |t| {
    assert_eq!(
        active_board(t, 1).await?.unwrap().get("members_ids"),
        Some(&Value::Null)
    );
    update(t, json!({"title":"Legacy rename"}), 200).await?;
    assert_eq!(
        active_board(t, 1).await?.unwrap().get("members_ids"),
        Some(&Value::Null)
    );
    assert_eq!(
        create(t, json!({"title":"Empty","membersIds":[]}), 201).await?["membersIds"],
        json!([])
    );
});
reference_test!(invalid_roster_is_atomic, SETUP, |t| {
    let archived = banned(t, "Banned", "board-banned-1").await?;
    let before = active_board(t, 1).await?.unwrap();
    let count = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM boards WHERE project_id=1")
            .fetch_one(&t.db)
    };
    let original = count().await?;
    for id in [2, archived] {
        create(t, json!({"title":"Rejected","membersIds":[id]}), 400).await?;
        update(t, json!({"title":"Rejected","membersIds":[id]}), 400).await?;
    }
    assert_eq!(count().await?, original);
    assert_eq!(active_board(t, 1).await?.unwrap()["title"], before["title"]);
    t.request(
        Some(OUTSIDER),
        Method::PUT,
        BOARD,
        Some(&json!({"membersIds":[1]})),
        404,
    )
    .await?;
});
reference_test!(roster_revalidates_departed_member, SETUP, |t| {
    add_member(t, 2).await?;
    update(t, json!({"membersIds":[2]}), 200).await?;
    t.sql("DELETE FROM project_members WHERE project_id=1 AND user_id=2")
        .await?;
    update(t, json!({"membersIds":[2]}), 400).await?;
});
