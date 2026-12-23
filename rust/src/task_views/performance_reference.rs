use super::*;
use crate::{auth::Auth, reference_db::db_case};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tracing_subscriber::{Layer, prelude::*};
#[derive(Clone, Default)]
struct Queries(Arc<AtomicUsize>);
impl<S: tracing::Subscriber> Layer<S> for Queries {
    fn on_event(&self, e: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if e.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}
impl Queries {
    fn count(&self) -> usize {
        self.0.swap(0, Ordering::Relaxed)
    }
}
fn assignment_loops(plan: &Value) -> u64 {
    let own = if plan["Relation Name"] == "task_assignees" {
        plan["Actual Loops"].as_u64().unwrap()
    } else {
        0
    };
    plan["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .map(assignment_loops)
        .fold(own, u64::max)
}
const SETUP: &str = include_str!("../../tests/reference/gantt.sql");
db_case!(executor_workload_uses_active_queue_columns, SETUP, |db| {
    sqlx::raw_sql(
        r#"
        UPDATE users SET erp_id='12' WHERE id=2;
        INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt")
        VALUES(1,2,now(),now());
    "#,
    )
    .execute(db)
    .await?;
    let workload_ids = async || -> anyhow::Result<Vec<i64>> {
        let query = concat!(
            "WITH input(viewer,executor,assigned,column_ids,statuses,search_term,sort_by,descending,",
            "page_limit,page_offset,with_options,ids_only,project_ids,assignee_ids) AS NOT MATERIALIZED (",
            "VALUES (1::int,'12'::text,true,ARRAY[]::int[],ARRAY[]::text[],'','dueDate',false,",
            "50::bigint,0::bigint,false,false,ARRAY[]::int[],ARRAY[]::int[])), ",
            include_str!("../personal.sql")
        );
        let result: Value = sqlx::query_scalar(query).fetch_one(db).await?;
        let mut ids = result["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["isProductionInProgress"] == true)
            .map(|item| item["task"]["id"].as_i64().unwrap())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        Ok(ids)
    };
    assert_eq!(workload_ids().await?, [1, 2]);
    sqlx::query(
        "UPDATE projects SET show_in_production=true, production_in_progress_column_ids=ARRAY[2] WHERE id=1"
    ).execute(db).await?;
    assert_eq!(workload_ids().await?, [2]);
});

db_case!(default_personal_pages_match_filtered_pages, SETUP, |db| {
    let app = App::isolated(db, Auth::isolated(None, None, "test")).await?;
    for scope in ["created", "assigned"] {
        for offset in ["0", "1"] {
            let mut filters = Filters(vec![
                ("scope".into(), scope.into()),
                ("limit".into(), "1".into()),
                ("offset".into(), offset.into()),
                ("includeColumnOptions".into(), "true".into()),
            ]);
            let page = personal_data(&app, 1, &filters, None, false).await?;
            filters.0.push(("projectIds".into(), "1".into()));
            let filtered = personal_data(&app, 1, &filters, None, false).await?;
            assert_eq!(page, filtered, "scope={scope}, offset={offset}");
        }
    }
});

db_case!(large_descriptions_are_read_once_per_board, SETUP, |db| {
    let mut tx = db.begin().await?;
    sqlx::raw_sql(r#"
        SET LOCAL work_mem='1MB';
        INSERT INTO tasks(title,description,task_number,column_id,created_by_id,"order","createdAt","updatedAt")
        SELECT 'Large '||n,repeat(md5(n::text),2048),100+n,1,1,n,now(),now()
        FROM generate_series(1,128)n;
        UPDATE tasks SET parent_task_id=1,description=NULL WHERE id=2;
    "#).execute(&mut *tx).await?;
    let ids: Vec<i32> = sqlx::query_scalar("SELECT id FROM tasks ORDER BY id DESC")
        .fetch_all(&mut *tx)
        .await?;
    let sql = format!(
        "EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) {}",
        include_str!("../task_cards.sql")
    );
    let plan: Value = sqlx::query_scalar(&sql)
        .bind(&ids)
        .bind(false)
        .bind(false)
        .bind(1)
        .fetch_one(&mut *tx)
        .await?;
    // One pass over the 8 MiB payload is 1024 PostgreSQL blocks.
    // Sorting can spill, but fetching children must not reread the payload for each parent.
    assert!(plan[0]["Plan"]["Temp Read Blocks"].as_u64().unwrap() < 4096);
    let cards = tasks::cards(&mut tx, ids.clone(), false, false, 1).await?;
    let returned: Vec<_> = cards
        .iter()
        .map(|c| c["id"].as_i64().unwrap() as i32)
        .collect();
    assert_eq!(returned, ids);
    assert_eq!(cards[0]["description"].as_str().unwrap().len(), 65536);
    let child = &cards.last().unwrap()["subtasks"][0];
    assert_eq!(child["id"], 2);
    assert_eq!(child.get("description"), Some(&Value::Null));
    assert!(child.get("subtasks").is_none());
});

db_case!(large_project_query_and_payload_limits, SETUP, |db| {
    sqlx::raw_sql(r#"
 INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES('Large Gantt QA','GANTTLOAD',1,now(),now());
 INSERT INTO boards(title,project_id,"order","createdAt","updatedAt") SELECT 'Load board '||n,2,n,now(),now() FROM generate_series(0,19)n;
 INSERT INTO board_columns(board_id,title,status,"createdAt","updatedAt") SELECT id,'Completed','completed',now(),now() FROM boards WHERE project_id=2 ORDER BY id;
 INSERT INTO users(initial,login,service_number,"createdAt","updatedAt") SELECT 'Load '||n,'Load '||n,'gantt-load-'||n,now(),now() FROM generate_series(1,600)n;
 INSERT INTO tasks(title,description,task_number,column_id,created_by_id,controller_ids,"order",start_date,due_date,"createdAt","updatedAt")
 SELECT 'Load task '||n,repeat('Synthetic task body ',100),n,4+(n-1)%20,3,ARRAY[3],n,'2026-10-01','2026-10-04',now(),now() FROM generate_series(1,6000)n;
 INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") SELECT id,3+(task_number-1)%600,now(),now() FROM tasks WHERE column_id>=4;
 INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") SELECT id,1,now(),now() FROM tasks WHERE column_id>=4 AND task_number%100=0;
 UPDATE tasks SET created_by_id=1 WHERE column_id>=4 AND task_number%100=1;
 "#).execute(db).await?;
    let app = App::isolated(db, Auth::isolated(None, None, "test")).await?;
    let session = Session {
        id: 1,
        cookie: None,
        access_token: None,
    };
    let counter = Queries::default();
    let subscriber = tracing_subscriber::registry().with(counter.clone());
    let _trace = tracing::subscriber::set_default(subscriber);
    let mut legacy = vec![];
    for id in 2..=21 {
        legacy.extend(
            tasks::board_tasks(
                State(app.clone()),
                Extension(session.clone()),
                Path(id),
                HeaderMap::new(),
            )
            .await?
            .0,
        );
    }
    let legacy_queries = counter.count();
    let legacy_bytes = serde_json::to_vec(&legacy)?.len();
    assert_eq!(legacy.len(), 6000);
    let result = gantt(
        State(app.clone()),
        Extension(session.clone()),
        Path(2),
        Query(vec![("assigneeIds".into(), "1".into())]),
    )
    .await?
    .0;
    let filtered_queries = counter.count();
    let filtered_bytes = serde_json::to_vec(&result)?.len();
    let explain = format!(
        "EXPLAIN (ANALYZE,FORMAT JSON) {}",
        include_str!("../gantt.sql")
    );
    let plan: Value = sqlx::query_scalar(&explain)
        .bind(2)
        .bind(1)
        .bind(vec![1])
        .bind(false)
        .fetch_one(db)
        .await?;
    assert_eq!(assignment_loops(&plan[0]["Plan"]), 1);
    counter.count();
    let all = gantt(
        State(app.clone()),
        Extension(session),
        Path(2),
        Query(vec![]),
    )
    .await?
    .0;
    let all_queries = counter.count();
    assert_eq!(result["total"], 120);
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), 120);
    for r in rows {
        let people = r["assignees"].as_array().unwrap();
        assert!(
            people.iter().any(|a| a["userId"] == 1)
                || (r["createdById"] == 1 && people.iter().any(|a| a["userId"] != 1))
        );
        assert_eq!(r["columnStatus"], "completed");
    }
    assert!(
        (1..=4).contains(&filtered_queries),
        "filtered SQL statements: {filtered_queries}"
    );
    assert!(
        legacy_queries > filtered_queries * 20,
        "legacy={legacy_queries}, filtered={filtered_queries}"
    );
    assert!(filtered_bytes < legacy_bytes / 50);
    assert_eq!(all["total"], 6000);
    assert!(
        (1..=4).contains(&all_queries),
        "unfiltered SQL statements: {all_queries}"
    );
    assert!(serde_json::to_vec(&all)?.len() < legacy_bytes / 4);
    let filters = Filters(vec![
        ("scope".into(), "assigned".into()),
        ("limit".into(), "50".into()),
    ]);
    let personal = personal_data(&app, 1, &filters, None, false).await?;
    assert!((1..=4).contains(&counter.count()));
    let rows = personal["items"].as_array().unwrap();
    assert_eq!(rows.len(), 50);
    assert_eq!(personal["hasMore"], true);
    let ids = personal_data(
        &app,
        1,
        &Filters(vec![("scope".into(), "assigned".into())]),
        None,
        true,
    )
    .await?;
    assert_eq!(counter.count(), 1);
    let ids = ids.as_array().unwrap();
    assert!(ids.len() > 50);
    for r in rows {
        assert!(ids.contains(&r["task"]["id"]));
        assert!(
            r["task"]["assignees"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["userId"] == 1)
        );
    }
});
