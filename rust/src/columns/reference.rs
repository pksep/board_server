use super::*;
use crate::reference_db::db_case;
const SETUP: &str = r#"
INSERT INTO users(id,initial,login,service_number,"createdAt","updatedAt") VALUES(42,'Owner','Owner','0042',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(7,'Project','PRJ',42,now(),now());
INSERT INTO boards(id,project_id,title,"createdAt","updatedAt") VALUES(5,7,'Board',now(),now());
INSERT INTO board_columns(id,board_id,title,"order","createdAt","updatedAt") VALUES(10,5,'First',0,now(),now()),(11,5,'Second',0,now(),now());
CREATE TABLE reorder_calls (id serial);
CREATE FUNCTION record_reorder() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO reorder_calls DEFAULT VALUES; RETURN NULL; END $$;
CREATE TRIGGER record_reorder AFTER UPDATE ON board_columns FOR EACH STATEMENT EXECUTE FUNCTION record_reorder();
"#;
db_case!(duplicates_keep_last_position_then_notify, SETUP, |db| {
    let mut events = vec![];
    reorder_columns(db, 5, 42, &[10, 11, 10], async |ids| {
        let actual: Vec<i32> =
            sqlx::query_scalar(r#"SELECT "order" FROM board_columns ORDER BY id"#)
                .fetch_all(db)
                .await
                .unwrap();
        assert_eq!(actual, [2, 1]);
        events.push(ids.to_vec());
    })
    .await?;
    assert_eq!(events, [vec![10, 11, 10]]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM reorder_calls")
            .fetch_one(db)
            .await?,
        1
    );
});
