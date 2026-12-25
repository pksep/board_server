use super::*;
use crate::reference_db::db_case;
use serde_json::{Value, json};
use sqlx::PgPool;

db_case!(
    task_activity_index_repairs_legacy_definitions_and_replays,
    r#"CREATE TABLE activity_events(id int PRIMARY KEY, entity_type text, entity_id text);
       CREATE TABLE "SequelizeMeta"(name varchar(255) PRIMARY KEY);
       INSERT INTO activity_events VALUES(1,'task','001'),(2,'task','bad'),(3,'task','2147483648');"#,
    false,
    |db| {
        let original = MIGRATIONS
            .iter()
            .find(|m| m.name.starts_with("20261123120000-"))
            .unwrap();
        let replay = MIGRATIONS
            .iter()
            .find(|m| m.name.starts_with("20261125120000-repair"))
            .unwrap();
        let compatibility = MIGRATIONS
            .iter()
            .find(|m| m.name == "20261207120000-task-activity-postgres15-compat")
            .unwrap();
        let mut connection = db.acquire().await?;
        // Simulate an interrupted old build, left invalid by malformed history.
        assert!(sqlx::query("CREATE INDEX CONCURRENTLY activity_events_task_lookup_idx ON activity_events ((entity_id::integer),id) WHERE entity_type='task'")
            .execute(&mut *connection).await.is_err());
        apply(&mut connection, original, true).await?;
        let valid: bool = sqlx::query_scalar("SELECT indisvalid FROM pg_index WHERE indexrelid='activity_events_task_lookup_idx'::regclass")
            .fetch_one(&mut *connection).await?;
        assert!(valid);
        let converted: Vec<Option<i32>> = sqlx::query_scalar(
            "SELECT public.activity_task_entity_id(entity_id) FROM activity_events ORDER BY id",
        )
        .fetch_all(&mut *connection)
        .await?;
        assert_eq!(converted, [Some(1), None, None]);
        // The replay also replaces a valid pre-repair definition.
        sqlx::raw_sql("DROP INDEX activity_events_task_lookup_idx; CREATE INDEX activity_events_task_lookup_idx ON activity_events(entity_id,id)")
            .execute(&mut *connection).await?;
        apply(&mut connection, replay, true).await?;
        let definition: String = sqlx::query_scalar(
            "SELECT pg_get_indexdef('activity_events_task_lookup_idx'::regclass)",
        )
        .fetch_one(&mut *connection)
        .await?;
        assert!(definition.contains("activity_task_entity_id"));
        apply(&mut connection, replay, false).await?;
        apply(&mut connection, original, false).await?;
        apply(&mut connection, original, true).await?;
        apply(&mut connection, replay, true).await?;
        // Existing ledgers must receive the corrected function without rerunning
        // old migrations, even if an empty history allowed their index to finish.
        sqlx::raw_sql(r#"CREATE OR REPLACE FUNCTION public.activity_task_entity_id(value text)
            RETURNS integer LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE AS $fn$
            BEGIN IF pg_catalog.pg_input_is_valid(value,'integer') THEN RETURN value::integer; END IF; RETURN NULL; END; $fn$;"#)
            .execute(&mut *connection).await?;
        apply(&mut connection, compatibility, true).await?;
        apply(&mut connection, compatibility, false).await?;
        apply(&mut connection, compatibility, true).await?;
        let modern: bool =
            sqlx::query_scalar("SELECT current_setting('server_version_num')::integer >= 160000")
                .fetch_one(&mut *connection)
                .await?;
        let flags: (String, String, bool) = sqlx::query_as(
            "SELECT proparallel::text,provolatile::text,proisstrict FROM pg_proc
             WHERE oid='public.activity_task_entity_id(text)'::regprocedure",
        )
        .fetch_one(&mut *connection)
        .await?;
        assert_eq!(
            flags,
            (if modern { "s" } else { "u" }.into(), "i".into(), true)
        );
        sqlx::raw_sql(
            "ALTER TABLE activity_events SET(parallel_workers=2);
            SET max_parallel_workers_per_gather=2; SET min_parallel_table_scan_size=0;
            SET parallel_setup_cost=0; SET parallel_tuple_cost=0;",
        )
        .execute(&mut *connection)
        .await?;
        let total: i64 = sqlx::query_scalar(
            "SELECT sum(public.activity_task_entity_id(entity_id)) FROM activity_events",
        )
        .fetch_one(&mut *connection)
        .await?;
        assert_eq!(total, 1);
        for value in [
            Some("001"),
            Some("+001"),
            Some("\t1\r\n"),
            Some("-0"),
            Some("-001"),
            Some("2147483647"),
            Some("-2147483648"),
            Some("2147483648"),
            Some("-2147483649"),
            Some("external"),
            Some("1.0"),
            Some(""),
            Some("+"),
            None,
        ] {
            let native = sqlx::query_scalar::<_, Option<i32>>("SELECT $1::text::integer")
                .bind(value)
                .fetch_one(&mut *connection)
                .await;
            let expected = match native {
                Ok(id) => id,
                Err(sqlx::Error::Database(error)) => {
                    assert!(matches!(error.code().as_deref(), Some("22P02" | "22003")));
                    None
                }
                Err(error) => return Err(error.into()),
            };
            let safe: Option<i32> = sqlx::query_scalar("SELECT public.activity_task_entity_id($1)")
                .bind(value)
                .fetch_one(&mut *connection)
                .await?;
            assert_eq!(safe, expected);
        }
        sqlx::query("SET enable_seqscan=off")
            .execute(&mut *connection)
            .await?;
        let plan: Value = sqlx::query_scalar("EXPLAIN (FORMAT JSON) SELECT id FROM activity_events WHERE entity_type='task' AND public.activity_task_entity_id(entity_id)=1")
            .fetch_one(&mut *connection).await?;
        assert!(plan.to_string().contains("activity_events_task_lookup_idx"));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity_events")
                .fetch_one(&mut *connection)
                .await?,
            3
        );
    }
);
db_case!(
    active_task_number_index_supports_lookup_and_rollback,
    r#"CREATE TABLE tasks(id int PRIMARY KEY, task_number int, "deletedAt" timestamptz);
       CREATE TABLE "SequelizeMeta"(name varchar(255) PRIMARY KEY);
       INSERT INTO tasks SELECT n, n, CASE WHEN n % 2 = 0 THEN now() END
       FROM generate_series(1, 30000) n;
       ANALYZE tasks;"#,
    false,
    |db| {
        let m = MIGRATIONS
            .iter()
            .find(|m| m.name == "20261225150000-add-active-task-number-index")
            .unwrap();
        let mut connection = db.acquire().await?;
        apply(&mut connection, m, true).await?;
        let plan: Vec<String> = sqlx::query_scalar(
            r#"EXPLAIN SELECT id FROM tasks WHERE task_number=1109 AND "deletedAt" IS NULL"#,
        )
        .fetch_all(&mut *connection)
        .await?;
        assert!(
            plan.iter()
                .any(|line| line.contains("tasks_active_number_idx"))
        );

        apply(&mut connection, m, false).await?;
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT to_regclass('tasks_active_number_idx') IS NULL")
                .fetch_one(&mut *connection)
                .await?
        );
        apply(&mut connection, m, true).await?;
    }
);

async fn migration(db: &PgPool, name: &str, up: bool) -> Result<()> {
    let m = MIGRATIONS
        .iter()
        .find(|m| m.name.starts_with(name))
        .unwrap();
    sqlx::raw_sql(if up { m.up } else { m.down })
        .execute(db)
        .await?;
    Ok(())
}
async fn fields(db: &PgPool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT column_name FROM information_schema.columns WHERE table_schema='public' AND table_name='tasks'").fetch_all(db).await?)
}
async fn rows(db: &PgPool) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM tasks")
        .fetch_one(db)
        .await?)
}
async fn statuses(db: &PgPool) -> Result<Vec<Option<String>>> {
    Ok(
        sqlx::query_scalar("SELECT status FROM board_columns ORDER BY id")
            .fetch_all(db)
            .await?,
    )
}

db_case!(
    responsibles_norms_and_merged_statuses,
    r#"
CREATE TABLE tasks(id int PRIMARY KEY,title text,controller_ids int[],"deletedAt" timestamptz);
CREATE TABLE board_columns(id int PRIMARY KEY,status text,"deletedAt" timestamptz);
INSERT INTO tasks VALUES(1,'Active',ARRAY[7],NULL),(2,'Archived',ARRAY[9],now());
INSERT INTO board_columns VALUES(1,'in_review',NULL),(2,'completed',NULL),(3,NULL,NULL),(4,'in_review',now()),(5,'queued',NULL);"#,
    false,
    |db| {
        let norm = "20261105120000";
        let status = "20261105121000";
        for _ in 0..2 {
            migration(db, norm, true).await?;
        }
        let actual: Vec<Value> =
            sqlx::query_scalar("SELECT to_jsonb(t)-'id'-'deletedAt' FROM tasks t ORDER BY id")
                .fetch_all(db)
                .await?;
        assert_eq!(
            actual,
            vec![
                json!({"title":"Active","controller_ids":[7],"responsible_ids":[],"time_norm_minutes":null}),
                json!({"title":"Archived","controller_ids":[9],"responsible_ids":[],"time_norm_minutes":null})
            ]
        );
        sqlx::query("UPDATE tasks SET responsible_ids=ARRAY[7,9],time_norm_minutes=90 WHERE id=1")
            .execute(db)
            .await?;
        for change in ["time_norm_minutes=0", "responsible_ids=ARRAY[NULL]::int[]"] {
            assert!(
                sqlx::query(&format!("UPDATE tasks SET {change} WHERE id=1"))
                    .execute(db)
                    .await
                    .is_err()
            );
        }
        for _ in 0..2 {
            migration(db, status, true).await?;
        }
        assert_eq!(
            json!(statuses(db).await?),
            json!(["completed", "completed", null, "completed", "queued"])
        );
        sqlx::query("UPDATE board_columns SET status='queued' WHERE id=4")
            .execute(db)
            .await?;
        migration(db, status, false).await?;
        assert_eq!(
            json!(statuses(db).await?),
            json!(["in_review", "completed", null, "queued", "queued"])
        );
        migration(db, norm, false).await?;
        let remaining = fields(db).await?;
        assert!(
            !remaining
                .iter()
                .any(|f| f == "responsible_ids" || f == "time_norm_minutes")
        );
        assert_eq!(rows(db).await?, 2);
    }
);
db_case!(
    owner_fallback_repeatable,
    r#"
CREATE TABLE projects(id int PRIMARY KEY,created_by_id int);
CREATE TABLE boards(id int PRIMARY KEY,project_id int);
CREATE TABLE board_columns(id int PRIMARY KEY,board_id int);
CREATE TABLE tasks(id int PRIMARY KEY,column_id int,created_by_id int,controller_ids int[]);
INSERT INTO projects VALUES(1,11),(2,22); INSERT INTO boards VALUES(1,1),(2,2); INSERT INTO board_columns VALUES(1,1),(2,2);
INSERT INTO tasks VALUES(1,1,7,NULL),(2,1,8,ARRAY[]::int[]),(3,2,9,ARRAY[33]);"#,
    false,
    |db| {
        let name = "20261021160000";
        migration(db, name, true).await?;
        let result: Vec<(i32, i32, Vec<i32>)> =
            sqlx::query_as("SELECT id,created_by_id,controller_ids FROM tasks ORDER BY id")
                .fetch_all(db)
                .await?;
        assert_eq!(
            result,
            [(1, 7, vec![11]), (2, 8, vec![11]), (3, 9, vec![33])]
        );
        sqlx::raw_sql("UPDATE tasks SET controller_ids=ARRAY[]::int[] WHERE id=3; INSERT INTO tasks(id,column_id,created_by_id) VALUES(4,2,10)").execute(db).await?;
        let recovered: Vec<Vec<i32>> =
            sqlx::query_scalar("SELECT controller_ids FROM tasks WHERE id IN(3,4) ORDER BY id")
                .fetch_all(db)
                .await?;
        assert_eq!(recovered, [vec![22], vec![22]]);
        sqlx::query("UPDATE tasks SET controller_ids=ARRAY[44] WHERE id=1")
            .execute(db)
            .await?;
        migration(db, name, true).await?;
        let first = || {
            sqlx::query_scalar::<_, Vec<i32>>("SELECT controller_ids FROM tasks WHERE id=1")
                .fetch_one(db)
        };
        assert_eq!(first().await?, [44]);
        for bad in ["ARRAY[0]", "ARRAY[NULL]::int[]"] {
            assert!(
                sqlx::query(&format!("UPDATE tasks SET controller_ids={bad} WHERE id=1"))
                    .execute(db)
                    .await
                    .is_err()
            );
        }
        for _ in 0..2 {
            migration(db, name, false).await?;
        }
        assert!(
            sqlx::query("UPDATE tasks SET controller_ids=ARRAY[]::int[] WHERE id=1")
                .execute(db)
                .await
                .is_err()
        );
        migration(db, name, true).await?;
        sqlx::query("UPDATE tasks SET controller_ids=NULL WHERE id=1")
            .execute(db)
            .await?;
        assert_eq!(first().await?, [11]);
    }
);
db_case!(
    author_backfill_nonempty_and_rollback,
    r#"
CREATE TABLE tasks(id int PRIMARY KEY,created_by_id int NOT NULL,title text,"deletedAt" timestamptz);
INSERT INTO tasks VALUES(1,7,'Active',NULL),(2,9,'Archived',now());"#,
    false,
    |db| {
        let name = "20261016120000";
        migration(db, name, true).await?;
        let controllers: Vec<Vec<i32>> =
            sqlx::query_scalar("SELECT controller_ids FROM tasks ORDER BY id")
                .fetch_all(db)
                .await?;
        assert_eq!(controllers, [vec![7], vec![9]]);
        for invalid in ["ARRAY[]::int[]", "NULL", "ARRAY[NULL]::int[]", "ARRAY[0]"] {
            assert!(
                sqlx::query(&format!(
                    "UPDATE tasks SET controller_ids={invalid} WHERE id=1"
                ))
                .execute(db)
                .await
                .is_err()
            );
        }
        sqlx::query("UPDATE tasks SET controller_ids=ARRAY[11,12] WHERE id=1")
            .execute(db)
            .await?;
        migration(db, name, true).await?;
        let row: (Vec<i32>, i32, String) =
            sqlx::query_as("SELECT controller_ids,created_by_id,title FROM tasks WHERE id=1")
                .fetch_one(db)
                .await?;
        assert_eq!(row, (vec![11, 12], 7, "Active".into()));
        migration(db, name, false).await?;
        assert!(!fields(db).await?.iter().any(|f| f == "controller_ids"));
        assert_eq!(rows(db).await?, 2);
    }
);
