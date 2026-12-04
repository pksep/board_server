use super::*;
use crate::reference_db::db_case;
const SETUP: &str = r#"
INSERT INTO users(id,initial,login,service_number,"createdAt","updatedAt") SELECT i,'User '||i,'User '||i,'m-'||i,now(),now() FROM unnest(ARRAY[2,3,10,99]) i;
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(10,'Project','MEM',10,now(),now());
INSERT INTO project_members(project_id,user_id,"createdAt","updatedAt") VALUES(10,2,now(),now()),(10,3,now(),now());"#;
db_case!(allows_project_assignees_with_repeated_ids, SETUP, |db| {
    let mut tx = db.begin().await?;
    members(&mut tx, 10, &[3, 2, 3]).await?;
    tx.commit().await?;
});
db_case!(outside_assignee_has_original_error, SETUP, |db| {
    let mut tx = db.begin().await?;
    let err = members(&mut tx, 10, &[2, 99]).await.unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        err.1,
        "Исполнителями могут быть только активные участники проекта"
    );
});
db_case!(archived_member_cannot_be_assigned, SETUP, |db| {
    sqlx::query("UPDATE users SET ban=true WHERE id=2")
        .execute(db)
        .await?;
    let mut tx = db.begin().await?;
    assert_eq!(
        members(&mut tx, 10, &[2]).await.unwrap_err().0,
        StatusCode::BAD_REQUEST
    );
});
db_case!(active_member_ids_locked_in_transaction, SETUP, |db| {
    let mut tx = db.begin().await?;
    assert_eq!(active_members(&mut tx, 10, None).await?, [2, 3]);
    for q in [
        "SELECT id FROM users WHERE id=2 FOR UPDATE NOWAIT",
        "SELECT id FROM project_members WHERE user_id=2 FOR UPDATE NOWAIT",
    ] {
        let e = sqlx::query(q).execute(db).await.unwrap_err();
        assert_eq!(
            e.as_database_error().unwrap().code().as_deref(),
            Some("55P03")
        );
    }
    tx.commit().await?;
});
