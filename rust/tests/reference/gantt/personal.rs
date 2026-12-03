use super::*;
mod project_filters;
pub(super) async fn page(t: &Case, q: &str) -> Result<Value> {
    t.get(&format!("/tasks/personal?{q}")).await
}
pub(super) async fn counter_ids(t: &Case, q: &str) -> Result<Value> {
    Ok(t.get(&format!("/tasks/personal/comment-counters?{q}"))
        .await?["taskIds"]
        .clone())
}
async fn outsider(t: &Case, q: &str) -> Result<Value> {
    t.request(
        OUTSIDER,
        Method::GET,
        &format!("/tasks/personal?{q}"),
        None,
        200,
    )
    .await
}
pub(super) fn items(p: &Value) -> &Vec<Value> {
    p["items"].as_array().unwrap()
}
pub(super) fn task_ids(p: &Value) -> Vec<i64> {
    items(p)
        .iter()
        .map(|v| v["task"]["id"].as_i64().unwrap())
        .collect()
}
pub(super) fn item(p: &Value, id: i64) -> &Value {
    items(p).iter().find(|r| r["task"]["id"] == id).unwrap()
}
async fn progress(t: &Case, scope: &str) -> Result<()> {
    t.sql(r#"INSERT INTO tasks(title,task_number,column_id,created_by_id,parent_task_id,"createdAt","updatedAt")
    SELECT 'Progress child '||n,100+n,CASE WHEN n<3 THEN 3 ELSE 1 END,2,1,now(),now() FROM generate_series(0,9)n;
    INSERT INTO tasks(title,task_number,column_id,created_by_id,parent_task_id,"deletedAt","createdAt","updatedAt")
    VALUES('Archived child',110,3,2,1,now(),now(),now());
    INSERT INTO board_columns(board_id,title,status,"deletedAt","createdAt","updatedAt") VALUES(1,'Archived progress column','completed',now(),now(),now());
    INSERT INTO tasks(title,task_number,column_id,created_by_id,parent_task_id,"createdAt","updatedAt") VALUES('Child in archived column',111,4,2,1,now(),now())"#).await?;
    let q = format!("scope={scope}&limit=100");
    let p = page(t, &format!("{q}&columnStatuses=queued")).await?;
    assert_eq!(
        item(&p, 1)["subtaskCounter"],
        json!({"total":10,"completed":3})
    );
    for field in ["subtasks", "attachments"] {
        assert!(item(&p, 1)["task"].get(field).is_none());
    }
    t.sql("UPDATE board_columns SET status='in_progress' WHERE id=3")
        .await?;
    let p = page(t, &q).await?;
    assert_eq!(
        item(&p, 1)["subtaskCounter"],
        json!({"total":10,"completed":0})
    );
    if scope == "created" {
        assert_eq!(
            item(&p, 2)["subtaskCounter"],
            json!({"total":0,"completed":0})
        );
    }
    Ok(())
}
reference_test!(created_progress, SETUP, |t| {
    progress(t, "created").await?;
});
reference_test!(assigned_progress, SETUP, |t| {
    progress(t, "assigned").await?;
});

reference_test!(personal_scopes_and_light_rows, SETUP, |t| {
    t.sql(r#"UPDATE tasks SET due_date=NULL WHERE id=1;
    INSERT INTO tasks(title,task_number,column_id,created_by_id,parent_task_id,due_date,"createdAt","updatedAt") VALUES('Personal child',90,1,2,1,'2026-10-02',now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(4,1,now(),now())"#).await?;
    let created = page(t, "scope=created&limit=100").await?;
    let assigned = page(t, "scope=assigned&limit=100").await?;
    assert_eq!(task_ids(&created), [2, 3, 1]);
    assert_eq!(task_ids(&assigned), [4, 1]);
    for (scope, p) in [("created", &created), ("assigned", &assigned)] {
        let mut ids = task_ids(p);
        ids.sort_unstable();
        assert_eq!(counter_ids(t, &format!("scope={scope}")).await?, json!(ids));
    }
    for r in items(&assigned) {
        for field in ["attachments", "description", "subtasks"] {
            assert!(r["task"].get(field).is_none());
        }
        assert!(
            r["task"]["assignees"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["userId"] == 1)
        );
    }
    assert_eq!(item(&assigned, 1)["projectId"], 1);
    assert_eq!(item(&assigned, 1)["projectPrefix"], "GNTAA");
});

reference_test!(direct_counters_before_pagination, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(title,task_number,column_id,created_by_id,parent_task_id,"createdAt","updatedAt","deletedAt")
    SELECT 'Counter child '||n,100+n,CASE WHEN n=0 THEN 1 ELSE 3 END,2,1,now(),now(),CASE WHEN n=2 THEN now() END FROM generate_series(0,2)n"#).await?;
    let q = "scope=created&columnStatuses=queued";
    let limited = page(t, &format!("{q}&limit=1")).await?;
    let full = page(t, &format!("{q}&limit=100")).await?;
    assert_eq!(limited["total"], items(&full).len());
    assert_eq!(limited["hasMore"], items(&full).len() > 1);
    assert_eq!(
        item(&full, 1)["subtaskCounter"],
        json!({"total":2,"completed":1})
    );
    assert!(item(&full, 1)["task"].get("subtasks").is_none());
    let limited = page(t, "scope=created&limit=1").await?;
    assert_eq!(
        limited["total"],
        items(&page(t, "scope=created&limit=100").await?).len()
    );
    assert_eq!(limited["hasMore"], true);
    let beyond = page(t, "scope=created&offset=10000").await?;
    assert_eq!(beyond["items"], json!([]));
    assert_eq!(beyond["total"], limited["total"]);
    let empty = page(t, "scope=assigned&columnStatuses=archived").await?;
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["total"], 0);
    t.sql("UPDATE tasks SET column_id=3 WHERE id=4").await?;
    assert_eq!(
        item(&page(t, q).await?, 1)["subtaskCounter"],
        json!({"total":2,"completed":2})
    );
    t.sql(r#"UPDATE board_columns SET "deletedAt"=now() WHERE id=3"#)
        .await?;
    assert_eq!(
        item(&page(t, q).await?, 1)["subtaskCounter"],
        json!({"total":0,"completed":0})
    );
});

async fn filter_status(t: &Case, s: &str) -> Result<()> {
    t.sql(&format!(
        "UPDATE board_columns SET status='{s}' WHERE id IN(1,2)"
    ))
    .await?;
    let q = format!("scope=created&columnStatus={s}");
    let all = page(t, &format!("{q}&limit=100")).await?;
    let first = page(t, &format!("{q}&limit=1")).await?;
    let second = page(t, &format!("{q}&limit=1&offset={}", first["offset"])).await?;
    for p in [&first, &second] {
        assert_eq!(items(p).len(), 1);
        assert_eq!(p["items"][0]["columnStatus"], s);
    }
    assert_eq!(first["hasMore"], true);
    assert_eq!(second["hasMore"], items(&all).len() > 2);
    assert_ne!(task_ids(&first), task_ids(&second));
    assert_eq!(
        task_ids(&page(t, &format!("scope=assigned&columnStatus={s}")).await?),
        [1]
    );
    let done = page(t, "columnStatus=completed").await?;
    assert!(
        items(&done)
            .iter()
            .all(|r| r["columnStatus"] == "completed")
    );
    assert_eq!(task_ids(&done), [3]);
    assert!(items(&page(t, "columnStatus=queued").await?).is_empty());
    Ok(())
}
reference_test!(filter_progress, SETUP, |t| {
    filter_status(t, "in_progress").await?;
});
reference_test!(filter_archive, SETUP, |t| {
    filter_status(t, "archived").await?;
});
reference_test!(legacy_review_status, SETUP, |t| {
    t.sql("UPDATE board_columns SET status='completed' WHERE id=1")
        .await?;
    let ids = task_ids(&page(t, "columnStatus=completed").await?);
    for q in [
        "columnStatus=in_review",
        "columnStatuses=in_review&columnStatuses=completed",
    ] {
        assert_eq!(task_ids(&page(t, q).await?), ids);
    }
});
reference_test!(combined_statuses, SETUP, |t| {
    t.sql("UPDATE board_columns SET status='in_progress' WHERE id=1; UPDATE board_columns SET status='queued' WHERE id=2").await?;
    let expected = items(&page(t, "limit=100").await?)
        .iter()
        .filter(|r| {
            matches!(
                r["columnStatus"].as_str(),
                Some("completed" | "in_progress")
            )
        })
        .map(|r| r["task"]["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    let q = "columnStatuses=in_progress&columnStatuses=completed";
    let first = page(t, &format!("{q}&limit=1")).await?;
    let second = page(t, &format!("{q}&limit=1&offset={}", first["offset"])).await?;
    assert_eq!(first["hasMore"], true);
    assert_eq!(second["hasMore"], expected.len() > 2);
    assert_eq!(
        [task_ids(&first), task_ids(&second)].concat(),
        expected[..2]
    );
    assert_eq!(
        task_ids(&page(t, &format!("{q}&limit=100")).await?),
        expected
    );
});
reference_test!(column_choices, SETUP, |t| {
    t.sql(r#"UPDATE board_columns SET status='in_progress' WHERE id=1;
    INSERT INTO tasks(title,task_number,column_id,created_by_id,"createdAt","updatedAt") VALUES('Second personal task in column',90,1,1,now(),now())"#).await?;
    let full = page(t, "limit=100&includeColumnOptions=true").await?;
    let expected = items(&full)
        .iter()
        .filter(|r| r["task"]["columnId"] == 1)
        .map(|r| r["task"]["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    let q = "columnId=1&columnStatuses=in_progress&includeColumnOptions=true&limit=1";
    let first = page(t, q).await?;
    let second = page(t, &format!("{q}&offset={}", first["offset"])).await?;
    assert!(expected.len() > 1);
    assert_eq!(first["total"], expected.len());
    assert_eq!(
        [task_ids(&first), task_ids(&second)].concat(),
        expected[..2]
    );
    assert_eq!(first["columnOptions"], full["columnOptions"]);
    assert!(
        first["columnOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == 1 && r["title"] == "queued" && r["projectTitle"] == "Gantt QA")
    );
    assert!(second.get("columnOptions").is_none());
    let mismatch = page(t, &q.replace("in_progress", "queued")).await?;
    assert_eq!(mismatch["items"], json!([]));
    assert_eq!(mismatch["total"], 0);
    assert_eq!(mismatch["columnOptions"], first["columnOptions"]);
    let other = outsider(t, q).await?;
    assert!(items(&other).is_empty());
    assert!(
        other["columnOptions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != 1)
    );
    assert!(page(t, "limit=1").await?.get("columnOptions").is_none());
});
reference_test!(multiple_columns, SETUP, |t| {
    let q = "columnIds=1,3,1&search=ROOT&limit=1";
    let first = page(t, q).await?;
    assert_eq!(first["total"], 2);
    assert_eq!(task_ids(&first), [1]);
    assert_eq!(
        task_ids(&page(t, &format!("{q}&offset={}", first["offset"])).await?),
        [3]
    );
    let end = page(t, &format!("{q}&offset=2")).await?;
    assert!(items(&end).is_empty());
    assert_eq!(end["total"], 2);
    assert_eq!(end["hasMore"], false);
    assert_eq!(
        task_ids(&page(t, &format!("{q}&scope=assigned")).await?),
        [1]
    );
    assert_eq!(
        task_ids(&page(t, &format!("{q}&columnStatuses=completed")).await?),
        [3]
    );
    assert!(items(&outsider(t, &format!("{q}&scope=assigned")).await?).is_empty());
    assert_eq!(counter_ids(t, "columnIds=1,3").await?, json!([1, 3]));
});
reference_test!(literal_title_search, SETUP, |t| {
    t.sql(r#"UPDATE board_columns SET status='in_progress' WHERE id=1;
    INSERT INTO tasks(title,description,task_number,column_id,created_by_id,start_date,"createdAt","updatedAt") VALUES
    ('Первая сверка 20%_ПБЗ','',90,1,1,'2030-01-02',now(),now()),('Вторая сверка 20%_ПБЗ','',91,1,1,'2030-01-03',now(),now()),
    ('Сверка 200АПБЗ','Здесь есть 20%_ПБЗ, но только в описании',92,1,1,now(),now(),now()),('Сверка 20%_ПБЗ в другой колонке','',93,2,1,now(),now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(5,1,now(),now())"#).await?;
    let q = "search=+20%25_пбз+&columnId=1&columnStatuses=in_progress&sortBy=startDate&sortDirection=desc&limit=1";
    let first = page(t, q).await?;
    assert_eq!(first["total"], 2);
    assert_eq!(first["hasMore"], true);
    assert_eq!(task_ids(&first), [5]);
    assert_eq!(
        task_ids(&page(t, &format!("{q}&offset={}", first["offset"])).await?),
        [4]
    );
    let end = page(t, &format!("{q}&offset=10")).await?;
    assert!(items(&end).is_empty());
    assert_eq!(end["total"], 2);
    assert_eq!(end["hasMore"], false);
    assert_eq!(
        task_ids(&page(t, &format!("{q}&scope=assigned")).await?),
        [5]
    );
    assert!(items(&page(t, &q.replace("in_progress", "queued")).await?).is_empty());
});
reference_test!(global_sort_and_ties, SETUP, |t| {
    t.sql("UPDATE tasks SET start_date='2030-01-01',due_date=NULL WHERE id=1; UPDATE tasks SET due_date='2026-09-01' WHERE id=3").await?;
    let all = page(t, "limit=100").await?;
    assert_eq!(all["hasMore"], false);
    let mut offset = 0;
    let mut collected = vec![];
    loop {
        let p = page(t, &format!("limit=2&offset={offset}")).await?;
        collected.extend(task_ids(&p));
        let next = offset + items(&p).len();
        assert_eq!(p["offset"], next);
        offset = next;
        if p["hasMore"] == false {
            break;
        }
    }
    assert_eq!(collected, task_ids(&all));
    assert_eq!(collected, [3, 2, 1]);
    assert!(items(&all).last().unwrap()["task"]["dueDate"].is_null());
    let q = "sortBy=startDate&sortDirection=desc&limit=2";
    let first = page(t, q).await?;
    let second = page(t, &format!("{q}&offset={}", first["offset"])).await?;
    assert_eq!([task_ids(&first), task_ids(&second)].concat(), [1, 2, 3]);
});
reference_test!(personal_access_after_archive, SETUP, |t| {
    t.sql("UPDATE tasks SET created_by_id=2 WHERE id=1").await?;
    for scope in ["created", "assigned"] {
        assert!(!task_ids(&outsider(t, &format!("scope={scope}")).await?).contains(&1));
    }
    t.sql(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,2,now(),now())"#).await?;
    assert!(task_ids(&outsider(t, "scope=created").await?).contains(&1));
    t.sql("DELETE FROM project_members WHERE user_id=2").await?;
    assert!(!task_ids(&outsider(t, "scope=assigned").await?).contains(&1));
    for table in ["boards", "board_columns", "tasks", "projects"] {
        t.sql(&format!(
            r#"UPDATE {table} SET "deletedAt"=now() WHERE id=1"#
        ))
        .await?;
        assert!(!task_ids(&page(t, "scope=assigned").await?).contains(&1));
        if matches!(table, "boards" | "projects") {
            assert!(
                !counter_ids(t, "scope=assigned")
                    .await?
                    .as_array()
                    .unwrap()
                    .contains(&json!(1))
            );
        }
        t.sql(&format!(
            r#"UPDATE {table} SET "deletedAt"=NULL WHERE id=1"#
        ))
        .await?;
    }
});
reference_test!(authenticated_actor_controls_scope, SETUP, |t| {
    t.request(None, Method::GET, "/tasks/personal", None, 401)
        .await?;
    assert!(
        items(&page(t, "userId=2&scope=created&limit=100").await?)
            .iter()
            .all(|r| r["task"]["createdById"] == 1)
    );
});
