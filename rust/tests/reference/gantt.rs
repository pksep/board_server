//! src/modules/tasks/tests/tasks-gantt.integration.spec.ts (b03509c)
use super::*;
mod executors;
mod personal;

const SETUP: &str = include_str!("gantt.sql");
const GANTT: &str = "/projects/1/gantt";
const OWNER: Option<&str> = Some("qa.owner.token");
const OUTSIDER: Option<&str> = Some("qa.outsider.token");

fn ids(data: &Value) -> Vec<i64> {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_i64().unwrap())
        .collect()
}
fn row(data: &Value, id: i64) -> &Value {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
}
async fn read(t: &Case, query: &str) -> Result<Value> {
    t.get(&format!("{GANTT}?{query}")).await
}

reference_test!(ordered_roots_preserve_column_status_and_dates, SETUP, |t| {
    t.sql(r#"INSERT INTO boards(title,project_id,"order","createdAt","updatedAt") VALUES('Earlier',1,1,now(),now());
        INSERT INTO board_columns(board_id,title,"createdAt","updatedAt") VALUES(2,'Unset',now(),now());
        INSERT INTO tasks(title,task_number,column_id,created_by_id,parent_task_id,"createdAt","updatedAt") VALUES
        ('Earlier task',10,4,1,NULL,now(),now()),('Not a separate Gantt row',11,1,1,1,now(),now())"#).await?;
    let r = read(t, "").await?;
    assert_eq!(ids(&r), [4, 2, 3, 1]);
    assert_eq!(
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["columnStatus"].clone())
            .collect::<Vec<_>>(),
        vec![
            Value::Null,
            json!("in_progress"),
            json!("completed"),
            json!("queued")
        ]
    );
    assert_eq!(row(&r, 1)["startDate"], "2026-10-01T00:00:00.000Z");
    assert_eq!(row(&r, 1)["dueDate"], "2026-10-04T00:00:00.000Z");
    assert_eq!(row(&r, 1)["boardId"], 1);
    assert_eq!(r["total"], 4);
});

reference_test!(color_follows_moves_changes_and_clearing, SETUP, |t| {
    t.sql(
        "UPDATE board_columns SET color='var(--calendar-pink-stroke)' WHERE id=1;
           UPDATE board_columns SET color='var(--taskboard-blue-bg)' WHERE id=2",
    )
    .await?;
    let r = read(t, "").await?;
    assert_eq!(row(&r, 1)["columnColor"], "var(--calendar-pink-stroke)");
    assert_eq!(row(&r, 3).get("columnColor"), Some(&Value::Null));
    t.sql("UPDATE tasks SET column_id=2 WHERE id=1").await?;
    assert_eq!(
        row(&read(t, "").await?, 1)["columnColor"],
        "var(--taskboard-blue-bg)"
    );
    t.sql("UPDATE board_columns SET color='var(--status-warning)' WHERE id=2")
        .await?;
    assert_eq!(
        row(&read(t, "").await?, 1)["columnColor"],
        "var(--status-warning)"
    );
    t.sql("UPDATE board_columns SET color='' WHERE id=2")
        .await?;
    assert_eq!(row(&read(t, "").await?, 1)["columnColor"], "");
});

reference_test!(
    multiple_assignees_form_a_union_and_retain_every_assignment,
    SETUP,
    |t| {
        let r = read(t, "assigneeIds=1,2,1").await?;
        assert_eq!(ids(&r), [2, 1]);
        assert_eq!(r["total"], 2);
        let owner = read(t, "assigneeIds=1").await?;
        assert_eq!(ids(&owner), [2, 1]);
        assert_eq!(owner["total"], 2);
        assert_eq!(
            row(&owner, 1)["assignees"],
            json!([{"userId":1},{"userId":2}])
        );
        assert_eq!(read(t, "assigneeIds=2147483647").await?["items"], json!([]));
        let many = (1..=600)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(read(t, &format!("assigneeIds={many}")).await?["total"], 2);
    }
);

reference_test!(
    self_selection_includes_only_assigned_or_delegated_tasks,
    SETUP,
    |t| {
        t.sql(r#"INSERT INTO tasks(title,task_number,column_id,created_by_id,"order","createdAt","updatedAt") VALUES
        ('Created by another participant, assigned to me',20,1,2,5,now(),now()),('Created and assigned to another participant',21,1,2,6,now(),now());
        INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(4,1,now(),now()),(5,2,now(),now())"#).await?;
        let r = read(t, "assigneeIds=1").await?;
        assert_eq!(ids(&r), [2, 1, 4]);
        assert_eq!(r["total"], 3);
        assert_eq!(
            read(t, "assigneeIds=1&summaryOnly=true").await?,
            json!({"items":[],"total":3})
        );
        assert_eq!(ids(&read(t, "assigneeIds=2").await?), [2, 1, 5]);
        assert_eq!(read(t, "").await?["total"], 5);
        t.sql(r#"UPDATE tasks SET "deletedAt"=now() WHERE id=2"#)
            .await?;
        assert_eq!(read(t, "assigneeIds=1").await?["total"], 2);
        t.request(
            OUTSIDER,
            Method::GET,
            "/projects/1/gantt?assigneeIds=2",
            None,
            404,
        )
        .await?;
    }
);

reference_test!(archived_locations_hide_active_descendants, SETUP, |t| {
    t.sql(r#"UPDATE tasks SET "deletedAt"=now() WHERE id=1;
        UPDATE board_columns SET "deletedAt"=now() WHERE id=2;
        INSERT INTO boards(title,project_id,"deletedAt","createdAt","updatedAt") VALUES('Archived',1,now(),now(),now());
        INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Still active column',2,now(),now());
        INSERT INTO tasks(title,task_number,column_id,created_by_id,"createdAt","updatedAt") VALUES('Still active task',10,4,1,now(),now())"#).await?;
    assert_eq!(ids(&read(t, "").await?), [3]);
});

reference_test!(
    collapsed_groups_return_filtered_count_and_omit_card_bodies,
    SETUP,
    |t| {
        let summary = read(t, "assigneeIds=1&summaryOnly=true").await?;
        assert_eq!(summary, json!({"items":[],"total":2}));
        let full = read(t, "assigneeIds=1").await?;
        assert_eq!(full["total"], summary["total"]);
        let first = &full["items"][0];
        for name in ["description", "attachments", "subtasks"] {
            assert!(first.get(name).is_none())
        }
        assert!(first["assignees"][0].get("user").is_none());
        let original = t.get("/tasks/1").await?;
        assert!(
            original["description"]
                .as_str()
                .unwrap()
                .contains("Do not download")
        );
        assert_eq!(original["attachments"].as_array().unwrap().len(), 1);
    }
);

reference_test!(
    undated_assigned_tasks_appear_in_rows_and_collapsed_counts,
    SETUP,
    |t| {
        t.sql(r#"UPDATE tasks SET due_date=NULL;
        INSERT INTO tasks(title,task_number,column_id,created_by_id,"order",due_date,"createdAt","updatedAt")
        VALUES('Other participant without an execution date',10,1,2,5,NULL,now(),now());
        INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(4,2,now(),now())"#).await?;
        for (filter, expected) in [("1", vec![2, 1]), ("1,2", vec![2, 1, 4])] {
            let r = read(t, &format!("assigneeIds={filter}")).await?;
            assert_eq!(ids(&r), expected);
            assert_eq!(r["total"], expected.len());
            assert!(
                r["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v.get("dueDate") == Some(&Value::Null))
            );
            assert_eq!(
                read(t, &format!("assigneeIds={filter}&summaryOnly=true")).await?,
                json!({"items":[],"total":expected.len()})
            );
        }
        let all = read(t, "").await?;
        assert_eq!(ids(&all), [2, 3, 1, 4]);
        assert_eq!(all["total"], 4);
    }
);

reference_test!(unauthorized_removed_and_archived_projects, SETUP, |t| {
    for (user, status) in [(None, 401), (Some("invalid"), 401), (OUTSIDER, 404)] {
        t.request(user, Method::GET, GANTT, None, status).await?;
    }
    t.sql(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,2,now(),now())"#).await?;
    t.request(OUTSIDER, Method::GET, GANTT, None, 200).await?;
    t.sql("DELETE FROM project_members WHERE user_id=2").await?;
    t.request(OUTSIDER, Method::GET, GANTT, None, 404).await?;
    t.sql(r#"UPDATE projects SET "deletedAt"=now() WHERE id=1"#)
        .await?;
    t.request(OWNER, Method::GET, GANTT, None, 404).await?;
});

macro_rules! invalid_query {
    ($name:ident,$path:literal) => {
        reference_test!($name, SETUP, |t| {
            t.request(OWNER, Method::GET, $path, None, 400).await?;
        });
    };
}
invalid_query!(negative_gantt_assignee, "/projects/1/gantt?assigneeIds=-1");
invalid_query!(
    invalid_gantt_assignee_in_list,
    "/projects/1/gantt?assigneeIds=1,wrong"
);
invalid_query!(invalid_gantt_summary, "/projects/1/gantt?summaryOnly=maybe");
invalid_query!(invalid_personal_scope, "/tasks/personal?scope=wrong");
invalid_query!(personal_limit_exceeds_100, "/tasks/personal?limit=101");
invalid_query!(zero_personal_limit, "/tasks/personal?limit=0");
invalid_query!(negative_personal_offset, "/tasks/personal?offset=-1");
invalid_query!(
    invalid_personal_status,
    "/tasks/personal?columnStatus=invalid-status"
);
invalid_query!(
    invalid_second_personal_status,
    "/tasks/personal?columnStatuses[]=completed&columnStatuses[]=invalid-status"
);
invalid_query!(
    invalid_second_personal_column,
    "/tasks/personal?columnIds=1,invalid"
);
invalid_query!(negative_personal_column, "/tasks/personal?columnIds=1,-2");
invalid_query!(
    personal_column_overflow,
    "/tasks/personal?columnIds=2147483648"
);
