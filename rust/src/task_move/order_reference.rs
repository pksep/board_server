use super::*;
use crate::reference_db::db_case;
const SETUP: &str = r#"
INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") VALUES(42,'Owner','Owner','0042',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(1,'Project','ORD',42,now(),now());
INSERT INTO boards(id,project_id,title,"createdAt","updatedAt") VALUES(1,1,'Board',now(),now());
INSERT INTO board_columns(id,board_id,title,"createdAt","updatedAt") VALUES(1,1,'Column',now(),now());
ALTER TABLE tasks DISABLE TRIGGER tasks_restore_missing_controllers; ALTER TABLE tasks DROP CONSTRAINT tasks_controllers_nonempty;
INSERT INTO tasks(id,column_id,title,created_by_id,task_number,controller_ids,"order","createdAt","updatedAt") VALUES
(1,1,'Normal',42,1,ARRAY[42],9,now(),now()),(2,1,'Unchanged',42,2,ARRAY[]::int[],1,now(),now()),(3,1,'Legacy',42,3,ARRAY[]::int[],5,now(),now());
ALTER TABLE tasks ENABLE TRIGGER tasks_restore_missing_controllers;
CREATE TABLE written(statement_id serial, ids int[]);
CREATE FUNCTION record_order_write() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN INSERT INTO written(ids) SELECT array_agg(id ORDER BY id) FROM changed;RETURN NULL;END$$;
CREATE TRIGGER record_order_write AFTER UPDATE ON tasks REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION record_order_write();
"#;
db_case!(only_changed_rows_and_legacy_hooks, SETUP, |db| {
    let mut tx = db.begin().await?;
    persist_orders(&mut tx, &[(1, 9, false), (2, 1, true), (3, 5, true)]).await?;
    tx.commit().await?;
    let writes: Vec<Vec<i32>> = sqlx::query_scalar("SELECT ids FROM written ORDER BY ids")
        .fetch_all(db)
        .await?;
    assert_eq!(writes, [vec![1], vec![3]]);
    let rows: Vec<(i32, Vec<i32>)> =
        sqlx::query_as(r#"SELECT "order",controller_ids FROM tasks ORDER BY id"#)
            .fetch_all(db)
            .await?;
    assert_eq!(rows, [(0, vec![42]), (1, vec![]), (2, vec![42])]);
});
db_case!(normalized_column_has_no_write, SETUP, |db| {
    sqlx::raw_sql(r#"UPDATE tasks SET "order"=0 WHERE id=1; TRUNCATE written"#)
        .execute(db)
        .await?;
    let mut tx = db.begin().await?;
    persist_orders(&mut tx, &[(1, 0, false)]).await?;
    tx.commit().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM written")
            .fetch_one(db)
            .await?,
        0
    );
});
