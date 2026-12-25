use super::personal::{counter_ids, item, items, page, task_ids};
use super::*;
use crate::reference::upstream::Reply;
mod workload;

async fn identities(t: &Case, owner: i32, executor: i32) -> Result<()> {
    for (id, erp) in [(1, owner), (2, executor)] {
        sqlx::query("UPDATE users SET erp_id=$2 WHERE id=$1")
            .bind(id)
            .bind(erp.to_string())
            .execute(&t.db)
            .await?;
    }
    t.upstream.respond(move |c| {
        if c.path != "/api/auth/check" {
            return None;
        }
        let (erp, name, number) = match c.body["token"].as_str() {
            Some("qa.owner.token") => (owner, "Gantt Owner", "gantt-owner"),
            Some("qa.outsider.token") => (executor, "Gantt Outsider", "gantt-outsider"),
            _ => return None,
        };
        Some(Reply::Json(
            200,
            json!({"ok":true,"user":{"id":erp,"login":name,"initial":name,"tabel":number}}),
        ))
    });
    Ok(())
}
async fn member(t: &Case, id: i32) -> Result<()> {
    sqlx::query(r#"INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(1,$1,now(),now())"#).bind(id).execute(&t.db).await?;
    Ok(())
}
async fn prepare(t: &Case, erp: i32) -> Result<()> {
    identities(t, 1, erp).await?;
    member(t, 2).await
}
async fn executor(t: &Case, who: Option<&str>, erp: i32, paging: &str) -> Result<Value> {
    t.request(
        who,
        Method::GET,
        &format!("/tasks/by-executor?erpUserId={erp}&{paging}"),
        None,
        200,
    )
    .await
}
async fn work(
    t: &Case,
    user: Option<&str>,
    ids: &str,
    start: &str,
    end: &str,
    extra: &str,
) -> Result<Value> {
    let mut url = reqwest::Url::parse("http://localhost/tasks/executor-workload")?;
    url.query_pairs_mut()
        .append_pair("start", start)
        .append_pair("end", end);
    if !ids.is_empty() {
        url.query_pairs_mut().append_pair("erpUserIds", ids);
    }
    let path = format!("{}?{}&{extra}", url.path(), url.query().unwrap());
    t.request(user, Method::GET, &path, None, 200).await
}
async fn standard(t: &Case, ids: &str, extra: &str) -> Result<Value> {
    work(
        t,
        OWNER,
        ids,
        "2026-10-01T00:00:00Z",
        "2026-10-05T00:00:00Z",
        extra,
    )
    .await
}
async fn queue(t: &Case, id: i32) -> Result<Value> {
    let r = t
        .rpc(
            "board.production-planning.read",
            &json!({"resourceId":id,"taskIds":[],"includeAssigned":true}),
        )
        .await?;
    Ok(r["items"].clone())
}
async fn resources(t: &Case) -> Result<Value> {
    Ok(t.rpc("board.production-planning.resources", &json!({}))
        .await?["resourceIds"]
        .clone())
}
fn fields(r: &Value, key: &str) -> Vec<Value> {
    r.as_array()
        .unwrap()
        .iter()
        .map(|v| v[key].clone())
        .collect()
}
reference_test!(automatic_work_discovery, SETUP, |t| {
    let erp = 970001;
    prepare(t, erp).await?;
    t.sql("UPDATE tasks SET time_norm_minutes=CASE id WHEN 1 THEN 30 WHEN 2 THEN 90 END")
        .await?;
    assert!(
        resources(t)
            .await?
            .as_array()
            .unwrap()
            .contains(&json!(erp))
    );
    // ERP-1125 includes queued tasks with a positive time norm in the default queue.
    let queued = json!({"taskId":1,"title":"Root 0","timeNormMinutes":30,"dueDate":"2026-10-04T00:00:00.000Z","startDate":"2026-10-01T00:00:00.000Z","startDateRevision":0});
    let active = json!({"taskId":2,"title":"Root 1","timeNormMinutes":90,"dueDate":"2026-10-04T00:00:00.000Z","startDate":"2026-10-01T00:00:00.000Z","startDateRevision":0});
    assert_eq!(queue(t, erp).await?, json!([queued, active]));
    assert_eq!(
        t.rpc(
            "board.production-planning.read",
            &json!({"resourceId":erp,"taskIds":[1]})
        )
        .await?["items"],
        json!([queued])
    );
    t.sql("UPDATE board_columns SET status='queued' WHERE id=2")
        .await?;
    assert_eq!(queue(t, erp).await?, json!([queued, active]));
    t.sql("UPDATE board_columns SET status='completed' WHERE id IN (1,2)")
        .await?;
    assert_eq!(queue(t, erp).await?, json!([]));
    assert!(
        !resources(t)
            .await?
            .as_array()
            .unwrap()
            .contains(&json!(erp))
    );
    t.sql("UPDATE board_columns SET status='in_progress' WHERE id=2; UPDATE tasks SET time_norm_minutes=NULL WHERE id=2").await?;
    assert_eq!(queue(t, erp).await?, json!([]));
    t.sql("UPDATE tasks SET time_norm_minutes=90 WHERE id=2; DELETE FROM task_assignees WHERE task_id=2 AND user_id=2").await?;
    assert_eq!(queue(t, erp).await?, json!([]));
    assert!(
        !resources(t)
            .await?
            .as_array()
            .unwrap()
            .contains(&json!(erp))
    );
});
reference_test!(selected_columns_apply_to_all_production_views, SETUP, |t| {
    let erp = 975001;
    prepare(t, erp).await?;
    t.sql("UPDATE tasks SET time_norm_minutes=CASE id WHEN 1 THEN 30 WHEN 2 THEN 90 END")
        .await?;
    let project = t
        .request(
            OWNER,
            Method::PUT,
            "/projects/1",
            Some(&json!({"id":1,"showInProduction":true,"productionInProgressColumnIds":[1]})),
            200,
        )
        .await?;
    assert_eq!(project["productionInProgressColumnIds"], json!([1]));
    assert_eq!(fields(&queue(t, erp).await?, "taskId"), [json!(1)]);
    assert!(
        resources(t)
            .await?
            .as_array()
            .unwrap()
            .contains(&json!(erp))
    );
    let p = executor(t, OWNER, erp, "limit=1").await?;
    assert_eq!(task_ids(&p), [1]);
    assert_eq!(p["total"], 1);
    assert_eq!(p["hasMore"], false);
    assert_eq!(item(&p, 1)["columnStatus"], "queued");
    assert_eq!(item(&p, 1)["isProductionInProgress"], true);
    assert_eq!(
        fields(
            &standard(t, &erp.to_string(), "onlyProductionProjects=true").await?,
            "taskId"
        ),
        [json!(1)]
    );
    t.sql("UPDATE projects SET production_in_progress_column_ids=ARRAY[3]")
        .await?;
    assert!(task_ids(&executor(t, OWNER, erp, "").await?).is_empty());
    assert_eq!(task_ids(&page(t, "scope=assigned").await?), [1]);
    assert_eq!(queue(t, erp).await?, json!([]));
    assert!(
        !resources(t)
            .await?
            .as_array()
            .unwrap()
            .contains(&json!(erp))
    );
    t.sql("UPDATE projects SET production_in_progress_column_ids='{}'")
        .await?;
    assert_eq!(
        fields(&queue(t, erp).await?, "taskId"),
        [json!(1), json!(2)]
    );
    let p = executor(t, OWNER, erp, "").await?;
    assert_eq!(task_ids(&p), [1, 2]);
    assert_eq!(item(&p, 1)["isProductionInProgress"], true);
    assert_eq!(item(&p, 2)["isProductionInProgress"], true);

    t.sql("UPDATE board_columns SET status='completed' WHERE id=1")
        .await?;
    let p = executor(t, OWNER, erp, "").await?;
    assert_eq!(item(&p, 1)["isProductionInProgress"], false);
    assert_eq!(item(&p, 2)["isProductionInProgress"], true);
    assert_eq!(fields(&queue(t, erp).await?, "taskId"), [json!(2)]);
});
reference_test!(
    executor_column_selection_follows_moves_across_boards,
    SETUP,
    |t| {
        let erp = 975002;
        prepare(t, erp).await?;
        t.sql(
            r#"INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES('Second',1,now(),now());
               INSERT INTO board_columns(board_id,title,status,"createdAt","updatedAt")
                   VALUES(2,'in_progress','in_progress',now(),now());
               INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(3,2,now(),now());
               UPDATE tasks SET column_id=4 WHERE id=3;
               UPDATE tasks SET time_norm_minutes=60 WHERE id=2;
               UPDATE projects SET show_in_production=true,production_in_progress_column_ids=ARRAY[1,4]"#,
        )
        .await?;

        let p = executor(t, OWNER, erp, "limit=1&offset=1").await?;
        assert_eq!(task_ids(&p), [3]);
        assert_eq!(p["total"], 2);
        assert_eq!(p["hasMore"], false);
        // Full and saved queues must respect the column filter even for zero-minute tasks.
        for list in [json!("all"), json!([1, 2, 3])] {
            let request = json!({
                "resourceId": erp,
                "taskIds": [],
                "includeAssigned": true,
                "executorList": list
            });
            let response = t.rpc("board.production-planning.read", &request).await?;
            assert_eq!(fields(&response["items"], "taskId"), [json!(1), json!(3)]);
        }
        assert_eq!(queue(t, erp).await?, json!([]));

        t.sql("UPDATE tasks SET column_id=3 WHERE id=1; UPDATE tasks SET column_id=1 WHERE id=2")
            .await?;
        assert_eq!(task_ids(&executor(t, OWNER, erp, "").await?), [2, 3]);
        assert_eq!(fields(&queue(t, erp).await?, "taskId"), [json!(2)]);
        t.sql("UPDATE projects SET show_in_production=false")
            .await?;
        assert_eq!(task_ids(&executor(t, OWNER, erp, "").await?), [1, 2, 3]);
    }
);
reference_test!(explicit_start_revision_only, SETUP, |t| {
    let erp = 980001;
    prepare(t, erp).await?;
    t.sql("UPDATE tasks SET time_norm_minutes=60 WHERE id=2")
        .await?;
    for (body, n) in [
        (
            json!({"startDate":"2026-09-10T06:00:00Z","dueDate":"2026-10-14T06:00:00Z"}),
            1,
        ),
        (json!({"dueDate":"2026-10-15T06:00:00Z"}), 1),
        (json!({"startDate":"2026-09-10T08:00:00+02:00"}), 1),
        (json!({"startDate":"2026-09-11T06:00:00Z"}), 2),
    ] {
        let row = t
            .request(OWNER, Method::PUT, "/tasks/2", Some(&body), 200)
            .await?;
        assert_eq!(row["startDateRevision"], n);
        if let Some(d) = body["dueDate"].as_str() {
            let r = queue(t, erp).await?;
            assert_eq!(r.as_array().unwrap().len(), 1);
            assert_eq!(r[0]["startDateRevision"], 1);
            assert_eq!(r[0]["dueDate"], d.replace('Z', ".000Z"));
            assert_eq!(r[0]["startDate"], "2026-09-10T06:00:00.000Z");
        }
    }
});
reference_test!(executor_across_boards_and_subtasks, SETUP, |t| {
    let erp = 800001;
    prepare(t, erp).await?;
    t.sql(r#"UPDATE boards SET members_ids='[2]';
 INSERT INTO boards(title,project_id,members_ids,"createdAt","updatedAt") VALUES('Legacy members',1,NULL,now(),now()),('Separate board roster',1,'[]',now(),now());
 INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Second',2,now(),now()),('Excluded',3,now(),now());
 INSERT INTO tasks(title,description,task_number,column_id,parent_task_id,created_by_id,"createdAt","updatedAt") VALUES ('Assigned subtask','<p>Subtask body</p>',50,4,3,1,now(),now()),('Excluded assignment',NULL,51,5,NULL,1,now(),now());
 INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(4,2,now(),now()),(5,2,now(),now())"#).await?;
    let p = executor(t, OWNER, erp, "limit=1").await?;
    assert_eq!(task_ids(&p), [1]);
    assert_eq!(p["offset"], 1);
    assert_eq!(p["hasMore"], true);
    assert_eq!(
        p["items"][0]["task"]["description"],
        "<p>Do not download this body for Gantt</p>"
    );
    let p = executor(t, OWNER, erp, "offset=1&limit=100").await?;
    assert_eq!(task_ids(&p), [2, 4, 5]);
    assert_eq!(p["hasMore"], false);
    assert!(task_ids(&executor(t, OWNER, 2, "").await?).is_empty());
    t.sql(r#"UPDATE boards SET "deletedAt"=now() WHERE id=2; UPDATE boards SET members_ids='[]' WHERE id=1"#).await?;
    assert_eq!(task_ids(&executor(t, OWNER, erp, "").await?), [1, 2, 5]);
});
reference_test!(executor_tasks_survive_status_changes, SETUP, |t| {
    let erp = 850001;
    prepare(t, erp).await?;
    t.sql(r#"UPDATE boards SET members_ids='[2]';UPDATE tasks SET time_norm_minutes=90,linked_entity='{"type":"detal","id":17,"name":"Деталь","designation":"Д-17"}',column_id=3 WHERE id=1"#).await?;
    for s in [Some("completed"), Some("in_review"), Some("archived"), None] {
        sqlx::query("UPDATE board_columns SET status=$1 WHERE id=3")
            .bind(s)
            .execute(&t.db)
            .await?;
        let p = executor(t, OWNER, erp, "limit=1&offset=0").await?;
        assert_eq!(p["hasMore"], true);
        assert_eq!(task_ids(&p), [1]);
        let r = &item(&p, 1)["task"];
        assert_eq!(r["timeNormMinutes"], 90);
        let e = &r["linkedEntity"];
        assert_eq!(e["type"], "detal");
        assert_eq!(e["id"], 17);
        assert_eq!(e["designation"], "Д-17");
        assert_eq!(
            task_ids(&executor(t, OWNER, erp, "offset=1&limit=1").await?),
            [2]
        );
    }
    t.sql(r#"UPDATE tasks SET "deletedAt"=now() WHERE id=1"#)
        .await?;
    assert_eq!(task_ids(&executor(t, OWNER, erp, "limit=1").await?), [2]);
});
reference_test!(executor_vs_personal_access_and_archives, SETUP, |t| {
    let erp = 900001;
    identities(t, 1, erp).await?;
    assert!(task_ids(&executor(t, OWNER, erp, "").await?).is_empty());
    member(t, 2).await?;
    assert_eq!(task_ids(&executor(t, OWNER, erp, "").await?), [1, 2]);
    let p = page(t, "scope=assigned").await?;
    assert!(task_ids(&p).contains(&1));
    assert!(!task_ids(&p).contains(&2));
    assert!(
        items(&p)
            .iter()
            .all(|r| r["task"].get("description").is_none())
    );
    t.sql("DELETE FROM project_members WHERE user_id=2").await?;
    assert!(task_ids(&executor(t, OUTSIDER, erp, "").await?).is_empty());
    member(t, 2).await?;
    t.sql(r#"UPDATE tasks SET "deletedAt"=now() WHERE id=1; UPDATE board_columns SET "deletedAt"=now() WHERE id=2"#).await?;
    assert!(task_ids(&executor(t, OWNER, erp, "").await?).is_empty());
    t.sql(r#"UPDATE projects SET "deletedAt"=now()"#).await?;
    assert!(task_ids(&executor(t, OWNER, erp, "").await?).is_empty());
});
reference_test!(executor_validates_paging_and_auth, SETUP, |t| {
    for q in [
        "",
        "erpUserId=0",
        "erpUserId=abc",
        "erpUserId=1.5",
        "erpUserId=1&limit=101",
        "erpUserId=1&offset=-1",
    ] {
        t.request(
            OWNER,
            Method::GET,
            &format!("/tasks/by-executor?{q}"),
            None,
            400,
        )
        .await?;
    }
    t.request(
        None,
        Method::GET,
        "/tasks/by-executor?erpUserId=1",
        None,
        401,
    )
    .await?;
});
reference_test!(outside_project_planning_without_card_access, SETUP, |t| {
    let erp = 980001;
    identities(t, 1, erp).await?;
    t.sql(r#"INSERT INTO projects(title,prefix,created_by_id,attributes_owner_only,"createdAt","updatedAt") VALUES('РЕМОНТ','RGNTAA',2,false,now(),now());
 INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(2,2,now(),now());
 INSERT INTO boards(project_id,title,members_ids,"createdAt","updatedAt") VALUES(2,'РЕМОНТ','[2]',now(),now());
 INSERT INTO board_columns(board_id,title,status,"createdAt","updatedAt") VALUES(2,'В работе','in_progress',now(),now());
 INSERT INTO tasks(title,task_number,column_id,created_by_id,time_norm_minutes,start_date,due_date,"createdAt","updatedAt") VALUES('Починить станок',1,4,2,60,'2026-11-09T08:00Z','2026-11-09T09:00Z',now(),now());INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(4,2,now(),now());"#).await?;
    let p = executor(t, OWNER, erp, "limit=1").await?;
    assert_eq!(p["hasMore"], false);
    assert_eq!(p["offset"], 1);
    assert_eq!(task_ids(&p), [4]);
    let r = item(&p, 4);
    assert_eq!(r["projectId"], 2);
    assert_eq!(r["canReadTask"], false);
    let d = &r["displayContext"];
    assert_eq!(d["projectTitle"], "РЕМОНТ");
    assert_eq!(d["boardId"], 2);
    assert_eq!(d["boardTitle"], "РЕМОНТ");
    assert_eq!(d["columnTitle"], "В работе");
    assert_eq!(d["users"].as_array().unwrap().len(), 1);
    assert_eq!(d["users"][0]["id"], 2);
    assert_eq!(d["users"][0]["login"], "Gantt Outsider");
    assert_eq!(r["task"]["timeNormMinutes"], 60);
    let jobs = work(
        t,
        OWNER,
        &erp.to_string(),
        "2026-11-09T00:00:00Z",
        "2026-11-10T00:00:00Z",
        "",
    )
    .await?;
    assert_eq!(fields(&jobs, "taskId"), [json!(4)]);
    assert_eq!(jobs[0]["executorId"], erp);
    assert_eq!(jobs[0]["projectName"], "РЕМОНТ");
    assert_eq!(jobs[0]["timeNormMinutes"], 60);
    assert_eq!(
        work(
            t,
            OWNER,
            "",
            "2026-11-09T00:00:00Z",
            "2026-11-10T00:00:00Z",
            ""
        )
        .await?,
        jobs
    );
    assert!(!task_ids(&page(t, "scope=assigned").await?).contains(&4));
    assert!(
        !counter_ids(t, "scope=assigned")
            .await?
            .as_array()
            .unwrap()
            .contains(&json!(4))
    );
    t.request(OWNER, Method::GET, "/tasks/4", None, 404).await?;
    t.request(
        OWNER,
        Method::PUT,
        "/tasks/4",
        Some(&json!({"startDate":"2026-11-09T07:00:00Z"})),
        404,
    )
    .await?;
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT start_date='2026-11-09T08:00Z' FROM tasks WHERE id=4"
        )
        .fetch_one(&t.db)
        .await?
    );
    assert_eq!(
        item(&executor(t, OUTSIDER, erp, "").await?, 4)["canReadTask"],
        true
    );
});
