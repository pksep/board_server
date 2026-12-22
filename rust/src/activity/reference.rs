use super::*;
use crate::{
    auth::Session,
    http::App,
    realtime::socket_fixture::{Host, legacy},
    reference_db::db_case,
};
use anyhow::Result;
use axum::extract::Path;
const SETUP: &str = include_str!("../../tests/reference/activity_feed.sql");

db_case!(empty_access_does_not_read_locked_history, SETUP, |db| {
    let app = App::isolated(db, legacy()).await?;
    let mut lock = db.begin().await?;
    sqlx::query("LOCK activity_events IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await?;
    let page = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        feed(
            State(app),
            user(4),
            Query(Feed {
                scope: Some("all".into()),
                history: None,
                search: None,
                from: None,
                through: None,
                erp_actor_ids: None,
                before_id: None,
                after_id: None,
                limit: Some(20),
            }),
        ),
    )
    .await??;
    assert_eq!(
        page.0,
        json!({"items":[],"nextCursor":null,"accessibleProjectIds":[]})
    );
    lock.rollback().await?;
});

db_case!(
    legacy_task_ids_preserve_feed_counts_and_read_boundaries,
    SETUP,
    |db| {
        let (app, h) = board(db).await?;
        sqlx::raw_sql(
            r#"
        INSERT INTO tasks(id,title,task_number,column_id,created_by_id,"createdAt","updatedAt")
        VALUES(1,'Legacy task',1,1,1,now(),now());
        INSERT INTO activity_events(id,project_id,entity_type,entity_id,action_type)
        VALUES(1,1,'task','001','updated'),(2,1,'task','+1','updated'),
              (3,1,'task',' 1 ','updated'),(4,1,'task','broken','updated'),
              (5,1,'task','2147483648','updated');
        INSERT INTO activity_event_recipients(event_id,user_id,history_visible)
        SELECT id,2,true FROM activity_events;
    "#,
        )
        .execute(db)
        .await?;
        assert_eq!(mine(&app, None).await?, [3, 2, 1]);
        assert_eq!(counts(State(app.clone()), user(2)).await?.0["total"], 3);
        let result = mark(
            State(app.clone()),
            user(2),
            Json(Mark {
                task_id: Some(1),
                project_id: None,
                through_event_id: Some(2),
            }),
        )
        .await?;
        assert_eq!(result.0["throughEventId"], 2);
        assert_eq!(counts(State(app.clone()), user(2)).await?.0["total"], 1);
        let unread: Vec<i32> = sqlx::query_scalar(
        "SELECT event_id FROM activity_event_recipients WHERE read_at IS NULL ORDER BY event_id"
    ).fetch_all(db).await?;
        assert_eq!(unread, [3, 4, 5]);
        assert!(mine(&app, Some(3)).await?.is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_events")
                .fetch_one(db)
                .await?,
            5
        );
        h.close().await;
    }
);
fn user(id: i32) -> Extension<Session> {
    Extension(Session {
        id,
        cookie: None,
        access_token: None,
    })
}
fn event(task: i32, actor: Option<i32>, changes: Value) -> Event<'static> {
    Event {
        project: 1,
        task,
        actor,
        action: "updated",
        changes,
        metadata: json!({}),
    }
}
async fn board(db: &PgPool) -> Result<(App, Host)> {
    let auth = legacy();
    let mut app = App::isolated(db, auth.clone()).await?;
    let (layer, rt) = Realtime::new(db.clone(), auth, "/socket.io".into());
    app.realtime = rt.clone();
    Ok((app, Host::start(rt, layer).await?))
}
async fn new_task(app: &App) -> Result<()> {
    let (code,row)=crate::task_write::create(State(app.clone()),user(1),Path(1),Json(json!({"title":"Assigned task","assigneeIds":[2],"startDate":"2026-10-08","dueDate":"2026-10-12"}))).await?;
    assert_eq!(code, 201);
    assert_eq!(row.0["id"], 1);
    Ok(())
}
async fn mine(app: &App, after: Option<i32>) -> Result<Vec<i32>> {
    let r = feed(
        State(app.clone()),
        user(2),
        Query(Feed {
            scope: None,
            history: None,
            search: None,
            from: None,
            through: None,
            erp_actor_ids: None,
            limit: Some(20),
            before_id: None,
            after_id: after,
        }),
    )
    .await?;
    Ok(r.0["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_i64().unwrap() as i32)
        .collect())
}
db_case!(record_in_caller_transaction, SETUP, |db| {
    sqlx::query(r#"INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") VALUES(7,'Actor','Actor','007',now(),now())"#).execute(db).await?;
    let mut tx = db.begin().await?;
    let (id, _) = record(&mut tx, event(42, Some(7), json!([]))).await?;
    let row:Value=sqlx::query_scalar("SELECT jsonb_build_object('projectId',project_id,'entityType',entity_type,'entityId',entity_id,'actionType',action_type,'actorUserId',actor_user_id,'changes',changes,'metadata',metadata) FROM activity_events WHERE id=$1").bind(id).fetch_one(&mut *tx).await?;
    assert_eq!(
        row,
        json!({"projectId":1,"entityType":"task","entityId":"42","actionType":"updated","actorUserId":7,"changes":[],"metadata":{}})
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_events")
            .fetch_one(db)
            .await?,
        0
    );
    tx.rollback().await?;
});
db_case!(assignment_sides_notify_after_commit, SETUP, |db| {
    let (app, h) = board(db).await?;
    let mut a = h.ready_user(1).await?;
    let mut b = h.ready_user(2).await?;
    let mut tx = db.begin().await?;
    sqlx::query("SELECT setval('activity_events_id_seq',12,false)")
        .execute(&mut *tx)
        .await?;
    let (id, mut recipients) = record(
        &mut tx,
        event(
            42,
            None,
            json!([{"field":"assigneeIds","before":[1,1],"after":[2]}]),
        ),
    )
    .await?;
    recipients.sort();
    assert_eq!(id, 12);
    assert_eq!(recipients, [1, 2]);
    let stored: Vec<i32> = sqlx::query_scalar(
        "SELECT user_id FROM activity_event_recipients WHERE event_id=12 ORDER BY user_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(stored, [1, 2]);
    assert!(a.drained(1).await?.is_empty());
    assert!(b.drained(1).await?.is_empty());
    commit_events(tx, &app.realtime, vec![(id, recipients)]).await?;
    for c in [&mut a, &mut b] {
        assert_eq!(
            c.expect("activity:changed").await?[1],
            json!({"eventId":12})
        );
    }
    h.close().await;
});
#[test]
fn filter_unchanged_fields() {
    assert_eq!(
        crate::task_fields::changes(
            &json!({"title":"Задача","assigneeIds":[1,2],"priority":"low"}),
            &json!({"title":"Задача","assigneeIds":[1,2],"priority":"high"}),
            &["title", "assigneeIds", "priority"]
        ),
        json!([{"field":"priority","before":"low","after":"high"}])
    );
}
db_case!(descending_history_page, SETUP, |db| {
    let (app, h) = board(db).await?;
    sqlx::raw_sql(r#"INSERT INTO tasks(id,title,task_number,column_id,created_by_id,"createdAt","updatedAt") VALUES(42,'History',1,1,1,now(),now());
 INSERT INTO activity_events(id,project_id,entity_type,entity_id,action_type) SELECT n,1,'task','42','updated' FROM unnest(ARRAY[7,8,9,10]) n;"#).execute(db).await?;
    let q = serde_json::from_value(json!({"limit":2,"beforeId":10}))?;
    let r = crate::tasks::history(State(app), user(1), Path(42), Query(q))
        .await?
        .0;
    assert_eq!(
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].clone())
            .collect::<Vec<_>>(),
        [json!(9), json!(8)]
    );
    assert_eq!(r["nextCursor"], 8);
    h.close().await;
});
db_case!(rollback_preserves_recipients_and_feed, SETUP, |db| {
    let (app, h) = board(db).await?;
    new_task(&app).await?;
    let mut c = h.ready_user(2).await?;
    let before = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_event_recipients")
        .fetch_one(db)
        .await?;
    let mut tx = db.begin().await?;
    record(&mut tx, event(1, None, json!([]))).await?;
    assert!(c.drained(1).await?.is_empty());
    tx.rollback().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_event_recipients")
            .fetch_one(db)
            .await?,
        before
    );
    assert_eq!(mine(&app, None).await?.len(), 1);
    assert!(c.drained(1).await?.is_empty());
    h.close().await;
});
db_case!(late_commit_uses_own_event_id, SETUP, |db| {
    let (app, h) = board(db).await?;
    new_task(&app).await?;
    let mut c = h.ready_user(2).await?;
    let mut tx = db.begin().await?;
    let earlier = record(
        &mut tx,
        event(
            1,
            Some(1),
            json!([{"field":"priority","before":"low","after":"high"}]),
        ),
    )
    .await?;
    let first = earlier.0;
    let _ = crate::task_write::update(
        State(app.clone()),
        user(1),
        Path(1),
        Json(json!({"title":"Newer committed first"})),
    )
    .await?;
    let ids = mine(&app, None).await?;
    let newest = ids[0];
    assert!(newest > first);
    assert!(!ids.contains(&first));
    c.drained(1).await?;
    commit_events(tx, &app.realtime, vec![earlier]).await?;
    assert_eq!(
        c.expect("activity:changed").await?[1],
        json!({"eventId":first})
    );
    assert_eq!(mine(&app, Some(first - 1)).await?, [first, newest]);
    h.close().await;
});
