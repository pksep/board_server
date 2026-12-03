//! TasksService paginated column loading. IDs and matching/nonmatching rows mirror the repository fixtures.
use super::*;
const SETUP: &str = r#"
INSERT INTO users(id,initial,login,service_number,"createdAt","updatedAt") SELECT n,'User '||n,'User '||n,'page-'||n,now(),now() FROM unnest(ARRAY[7,15,22,30]) n;
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(1,'Pagination','PAG',7,now(),now());
INSERT INTO boards(id,project_id,title,"createdAt","updatedAt") VALUES(1,1,'Board',now(),now());
INSERT INTO board_columns(id,board_id,title,"createdAt","updatedAt") VALUES(10,1,'Column',now(),now()),(20,1,'Other column',now(),now());
INSERT INTO project_tags(id,project_id,label,color,"createdAt","updatedAt") VALUES(3,1,'Tag','blue',now(),now());
"#;
async fn check(
    t: &Case,
    q: &str,
    ids: &[i64],
    total: i64,
    limit: i64,
    offset: i64,
    roots: Option<i64>,
) -> Result<()> {
    let p = t
        .request(
            Some("qa.page.token"),
            Method::GET,
            &format!("/columns/10/tasks?{q}"),
            None,
            200,
        )
        .await?;
    let cards = p["items"].as_array().unwrap();
    assert_eq!(
        cards
            .iter()
            .map(|v| v["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(p["total"], total);
    assert_eq!(p["limit"], limit);
    assert_eq!(p["offset"], offset);
    assert_eq!(p["hasMore"], offset + (cards.len() as i64) < total);
    assert_eq!(p.get("rootTotal").map(|v| v.as_i64().unwrap()), roots);
    Ok(())
}

reference_test!(any_creator, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'','Task 10',0,now(),now()),
        (12,12,10,15,NULL,'','Task 12',1,now(),now()),
        (13,13,10,22,NULL,'','Task 13',2,now(),now())"#).await?;
    check(t, "creatorIds=7,15&limit=1&offset=1", &[12], 2, 1, 1, None).await?;
});

reference_test!(combined_creator_and_attributes, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'high','Task 10',0,now(),now()),
        (12,12,10,15,NULL,'high','Task 12',1,now(),now()),
        (13,13,10,22,NULL,'high','Task 13',2,now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(12,30,now(),now()),(13,30,now(),now());
    INSERT INTO task_tags(task_id,project_tag_id,"createdAt","updatedAt") VALUES(12,3,now(),now())"#).await?;
    check(
        t,
        "creatorIds=7,15&assigneeIds=30&priorities=high&tagIds=3&limit=5",
        &[12],
        1,
        5,
        0,
        None,
    )
    .await?;
});

reference_test!(nested_creator_groups_under_root, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'low','Task 10',0,now(),now()),
        (11,11,10,15,10,'medium','Task 11',1,now(),now()),
        (12,12,10,22,11,'high','Task 12',2,now(),now())"#).await?;
    check(
        t,
        "creatorIds=22&includeSubtasks=true&limit=5",
        &[10],
        1,
        5,
        0,
        None,
    )
    .await?;
});

reference_test!(flat_child_uses_own_creator, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'low','Task 10',0,now(),now()),
        (11,11,10,15,10,'medium','Task 11',1,now(),now())"#).await?;
    check(
        t,
        "creatorIds=15&includeSubtasks=true&flatSubtasks=true&limit=5",
        &[11],
        1,
        5,
        0,
        Some(0),
    )
    .await?;
});

reference_test!(parent_creator_and_child_assignee_are_separate, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'low','Task 10',0,now(),now()),
        (11,11,10,15,10,'medium','Task 11',1,now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(11,30,now(),now())"#).await?;
    check(
        t,
        "creatorIds=7&assigneeIds=30&includeSubtasks=true&limit=5",
        &[],
        0,
        5,
        0,
        None,
    )
    .await?;
});

reference_test!(only_requested_portion, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (1,1,10,7,NULL,'','Task 1',0,now(),now()),
        (2,2,10,7,NULL,'','Task 2',1,now(),now()),
        (3,3,10,7,NULL,'','Task 3',2,now(),now())"#).await?;
    check(t, "limit=1&offset=1", &[2], 3, 1, 1, None).await?;
});

reference_test!(child_title_selects_root, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'','Task 10',0,now(),now()),
        (11,11,10,7,10,'','макет',1,now(),now())"#).await?;
    check(t, "limit=5&offset=0&search=макет", &[10], 1, 5, 0, None).await?;
});

reference_test!(assignee_tag_priority_intersect, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'low','Task 10',0,now(),now()),
        (12,12,10,7,NULL,'high','Task 12',1,now(),now()),
        (11,11,10,7,10,'high','Task 11',2,now(),now()),
        (13,13,20,7,NULL,'','Task 13',3,now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(11,7,now(),now()),(12,7,now(),now());
    INSERT INTO task_tags(task_id,project_tag_id,"createdAt","updatedAt") VALUES(11,3,now(),now()),(13,3,now(),now())"#).await?;
    check(
        t,
        "limit=5&offset=0&assigneeIds=7&priorities=high&tagIds=3&includeSubtasks=true",
        &[10],
        1,
        5,
        0,
        None,
    )
    .await?;
});

reference_test!(deep_match_returns_root, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'low','Task 10',0,now(),now()),
        (11,11,10,15,10,'medium','Task 11',1,now(),now()),
        (12,12,10,22,11,'high','Task 12',2,now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(12,7,now(),now())"#).await?;
    check(
        t,
        "limit=5&offset=0&assigneeIds=7&priorities=high&includeSubtasks=true",
        &[10],
        1,
        5,
        0,
        None,
    )
    .await?;
});

reference_test!(moved_descendant_returns_root, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'low','Task 10',0,now(),now()),
        (11,11,20,15,10,'medium','Task 11',1,now(),now()),
        (12,12,20,22,11,'high','Task 12',2,now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(12,7,now(),now())"#).await?;
    check(
        t,
        "limit=5&offset=0&assigneeIds=7&includeSubtasks=true",
        &[10],
        1,
        5,
        0,
        None,
    )
    .await?;
});

reference_test!(flat_page_without_parent, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (99,99,20,7,NULL,'','Task 99',99,now(),now()),
        (8,8,10,7,99,'','Task 8',8,now(),now()),
        (9,9,10,7,99,'','Task 9',9,now(),now()),
        (10,10,10,7,99,'','Task 10',10,now(),now()),
        (11,11,10,7,99,'','Task 11',11,now(),now()),
        (12,12,10,7,99,'','Task 12',12,now(),now()),
        (13,13,10,7,99,'','Task 13',13,now(),now()),
        (14,14,10,7,99,'','Task 14',14,now(),now())"#).await?;
    check(
        t,
        "limit=1&offset=3&includeSubtasks=true&flatSubtasks=true",
        &[11],
        7,
        1,
        3,
        Some(0),
    )
    .await?;
});

reference_test!(flat_search_and_filters, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (99,99,20,7,NULL,'','Task 99',0,now(),now()),
        (11,11,10,7,99,'high','макет',1,now(),now()),
        (12,12,10,7,NULL,'high','Task 12',2,now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(11,7,now(),now()),(12,7,now(),now());
    INSERT INTO task_tags(task_id,project_tag_id,"createdAt","updatedAt") VALUES(11,3,now(),now())"#).await?;
    check(t,"limit=5&includeSubtasks=true&flatSubtasks=true&search=макет&priorities=high&assigneeIds=7&tagIds=3",&[11],1,5,0,Some(0)).await?;
});

reference_test!(flat_requires_subtasks, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (99,99,20,7,NULL,'','Task 99',0,now(),now()),
        (11,11,10,7,99,'','Task 11',1,now(),now())"#).await?;
    check(
        t,
        "limit=5&flatSubtasks=true&includeSubtasks=false",
        &[],
        0,
        5,
        0,
        None,
    )
    .await?;
});

reference_test!(hidden_children_do_not_match, SETUP, |t| {
    t.sql(r#"INSERT INTO tasks(id,task_number,column_id,created_by_id,parent_task_id,priority,title,"order","createdAt","updatedAt") VALUES
        (10,10,10,7,NULL,'low','Task 10',0,now(),now()),
        (11,11,10,15,10,'medium','Task 11',1,now(),now());
    INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(11,7,now(),now())"#).await?;
    check(
        t,
        "limit=5&offset=0&assigneeIds=7&includeSubtasks=false",
        &[],
        0,
        5,
        0,
        None,
    )
    .await?;
});
