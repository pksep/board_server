use super::*;
use crate::reference_db::db_case;
use serde_json::{Value, json};
use sqlx::PgPool;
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

db_case!(startup_with_restricted_runtime_role, "", |db| {
    let role = format!("board_runtime_test_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE ROLE {role} LOGIN"))
        .execute(db)
        .await?;
    sqlx::query(&format!("GRANT USAGE ON SCHEMA public TO {role}"))
        .execute(db)
        .await?;
    sqlx::query(&format!(r#"GRANT SELECT ON "SequelizeMeta" TO {role}"#))
        .execute(db)
        .await?;
    let mut url = reqwest::Url::parse(&std::env::var("BOARD_RUST_TEST_DATABASE_URL")?)?;
    url.set_path(db.connect_options().get_database().unwrap());
    url.set_username(&role).unwrap();
    url.set_password(None).unwrap();
    let can_create: bool =
        sqlx::query_scalar("SELECT has_schema_privilege($1, 'public', 'CREATE')")
            .bind(&role)
            .fetch_one(db)
            .await?;
    assert!(!can_create);
    let result = run(url.as_str(), "up", None).await;
    sqlx::query(&format!("DROP OWNED BY {role}"))
        .execute(db)
        .await?;
    sqlx::query(&format!("DROP ROLE {role}"))
        .execute(db)
        .await?;
    result?;
});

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
