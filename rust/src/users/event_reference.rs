//! ERP user creation, updates and availability from the original three services.
use super::*;
use crate::reference_db::db_case;
use anyhow::Result;

const EMPLOYEE: &str = r#"INSERT INTO users(id,erp_id,login,initial,service_number,role,ban,"createdAt","updatedAt")
    VALUES(7,'42','ivanov','Иванов','0042','-',false,now(),now())"#;
const AVAILABILITY: &str = r#"
INSERT INTO users(id,erp_id,initial,login,service_number,ban,"createdAt","updatedAt") VALUES(12,'81','Old','before','0081',false,now(),now());
INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES('Project','AVL',12,now(),now());
INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES('Board',1,now(),now());
INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES('Column',1,now(),now());
INSERT INTO tasks(title,task_number,column_id,created_by_id,"createdAt","updatedAt") SELECT 'Task '||n,n,1,12,now(),now() FROM generate_series(1,3)n;
INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") SELECT id,12,now(),now() FROM tasks;
"#;
fn entity() -> Value {
    json!({"id":42,"tabel":"0042","login":"ivanov","initial":"Иванов"})
}
async fn stored(db: &PgPool) -> Result<Vec<Value>> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(u) FROM users u ORDER BY id")
            .fetch_all(db)
            .await?,
    )
}
async fn assignments(db: &PgPool) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM task_assignees WHERE user_id=12")
            .fetch_one(db)
            .await?,
    )
}
async fn deliver(db: &PgPool, key: &str, body: Value) -> Result<Vec<(i32, bool)>> {
    let mut events = vec![];
    apply_event(db, key, body, async |id, ban| {
        events.push((id, ban));
    })
    .await?;
    Ok(events)
}
async fn ban_case(db: &PgPool, wrapped: bool) -> Result<()> {
    let body = json!({"entity":{"id":81,"banned":true}});
    let message = if wrapped {
        json!({"pattern":"user.ban","data":body})
    } else {
        body
    };
    assert_eq!(deliver(db, "user.ban", message).await?, [(12, true)]);
    assert_eq!(stored(db).await?[0]["ban"], true);
    assert_eq!(assignments(db).await?, 0);
    Ok(())
}
db_case!(direct_ban, AVAILABILITY, |db| {
    ban_case(db, false).await?;
});
db_case!(enveloped_ban, AVAILABILITY, |db| {
    ban_case(db, true).await?;
});
db_case!(availability_visible_only_after_commit, AVAILABILITY, |db| {
    let mut calls = vec![];
    apply_event(
        db,
        "user.ban",
        json!({"entity":{"id":81,"banned":true}}),
        async |uid, ban| {
            // An independent connection can only see committed changes.
            assert_eq!(stored(db).await.unwrap()[0]["ban"], true);
            assert_eq!(assignments(db).await.unwrap(), 0);
            calls.push((uid, ban));
        },
    )
    .await?;
    assert_eq!(calls, [(12, true)]);
});
db_case!(unban_does_not_restore_assignments, AVAILABILITY, |db| {
    sqlx::raw_sql("DELETE FROM task_assignees; UPDATE users SET ban=true WHERE id=12")
        .execute(db)
        .await?;
    assert_eq!(
        deliver(
            db,
            "user.ban",
            json!({"data":{"entity":{"id":81,"banned":false}}})
        )
        .await?,
        [(12, false)]
    );
    assert_eq!(stored(db).await?[0]["ban"], false);
    assert_eq!(assignments(db).await?, 0);
});
db_case!(changed_fields_and_cleanup_together, AVAILABILITY, |db| {
    let e = json!({"data":{"entity":{"id":81,"changedFields":[{"fieldName":"ban","currentValue":true},{"fieldName":"login","currentValue":"after"}]}}});
    assert_eq!(deliver(db, "user.change", e).await?, [(12, true)]);
    assert_eq!(stored(db).await?[0]["login"], "after");
    assert_eq!(assignments(db).await?, 0);
});
db_case!(failed_cleanup_rolls_back, AVAILABILITY, |db| {
    sqlx::raw_sql("CREATE FUNCTION fail_cleanup() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'database unavailable'; END $$; CREATE TRIGGER unavailable BEFORE DELETE ON task_assignees FOR EACH ROW EXECUTE FUNCTION fail_cleanup()").execute(db).await?;
    let mut emitted = false;
    let err = apply_event(
        db,
        "user.ban",
        json!({"data":{"entity":{"id":81,"banned":true}}}),
        async |_, _| {
            emitted = true;
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("database unavailable"));
    assert!(!emitted);
    assert_eq!(stored(db).await?[0]["ban"], false);
    assert_eq!(assignments(db).await?, 3);
});
async fn change(db: &PgPool, field: &str, wrapped: bool) -> Result<()> {
    sqlx::query("UPDATE users SET initial='Old'")
        .execute(db)
        .await?;
    let data =
        json!({"entity":{"id":42,(field):[{"fieldName":"initials","currentValue":" New "}]}});
    let e = if wrapped {
        json!({"pattern":"user.change","data":data})
    } else {
        data
    };
    assert_eq!(deliver(db, "user.change", e).await?, [(7, false)]);
    assert_eq!(stored(db).await?[0]["initial"], "New");
    Ok(())
}
db_case!(old_diff_direct, EMPLOYEE, |db| {
    change(db, "changeFields", false).await?;
});
db_case!(current_diff_enveloped, EMPLOYEE, |db| {
    change(db, "changedFields", true).await?;
});
async fn flag(db: &PgPool, field: &str) -> Result<()> {
    deliver(db, "user.ban", json!({"entity":{"id":"42",(field):true}})).await?;
    assert_eq!(stored(db).await?[0]["ban"], true);
    assert!(
        deliver(
            db,
            "user.ban",
            json!({"entity":{"id":"42",(field):"false"}})
        )
        .await
        .is_err()
    );
    assert_eq!(stored(db).await?[0]["ban"], true);
    Ok(())
}
db_case!(ban_field, EMPLOYEE, |db| {
    flag(db, "ban").await?;
});
db_case!(banned_field, EMPLOYEE, |db| {
    flag(db, "banned").await?;
});
db_case!(invalid_diff_before_lookup, EMPLOYEE, |db| {
    sqlx::raw_sql("UPDATE users SET initial='Old'; ALTER TABLE users RENAME TO unexpected_lookup")
        .execute(db)
        .await?;
    let err=deliver(db,"user.change",json!({"entity":{"id":"42","changeFields":[{"fieldName":"initial","currentValue":"New"},null]}})).await.unwrap_err();
    assert!(err.to_string().contains("invalid field"));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT initial FROM unexpected_lookup WHERE id=7")
            .fetch_one(db)
            .await?,
        "Old"
    );
});
db_case!(soft_delete_via_availability, EMPLOYEE, |db| {
    assert_eq!(
        deliver(db, "user.delete", json!({"entity":{"id":"42"}})).await?,
        [(7, true)]
    );
    assert_eq!(stored(db).await?[0]["ban"], true);
});
db_case!(create_when_both_keys_free, "", |db| {
    deliver(db, "user.create", json!({"entity":entity()})).await?;
    let rows = stored(db).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["erp_id"], "42");
    assert_eq!(rows[0]["service_number"], "0042");
    assert_eq!(rows[0]["login"], "ivanov");
});
db_case!(update_existing_number_keeps_id, EMPLOYEE, |db| {
    sqlx::query("UPDATE users SET erp_id='old-erp-id'")
        .execute(db)
        .await?;
    deliver(db, "user.create", json!({"entity":entity()})).await?;
    let rows = stored(db).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], 7);
    assert_eq!(rows[0]["erp_id"], "42");
});
db_case!(repeated_creation_has_no_write, EMPLOYEE, |db| {
    let before = stored(db).await?;
    for _ in 0..2 {
        assert!(
            deliver(db, "user.create", json!({"entity":entity()}))
                .await?
                .is_empty()
        );
    }
    assert_eq!(stored(db).await?, before);
});
db_case!(directory_adds_employee_without_login, "", |db| {
    sync_directory(db, directory_rows(json!([entity()])).unwrap()).await?;
    let rows = stored(db).await?;
    assert_eq!(rows.len(), 1);
    let u = &rows[0];
    assert_eq!(u["erp_id"], "42");
    assert_eq!(u["service_number"], "0042");
    assert_eq!(u["ban"], false);
    assert_eq!(u["role"], "-");
});
db_case!(directory_preserves_blocked_profile, EMPLOYEE, |db| {
    sqlx::query("UPDATE users SET erp_id=NULL,ban=true,login='existing'")
        .execute(db)
        .await?;
    let before = stored(db).await?;
    sync_directory(db, directory_rows(json!([entity()])).unwrap()).await?;
    assert_eq!(stored(db).await?, before);
});
db_case!(concurrent_insert_reloads_once, "", |db| {
    let mut pending = db.begin().await?;
    sqlx::raw_sql(r#"INSERT INTO users(id,erp_id,initial,login,service_number,ban,"createdAt","updatedAt") VALUES(7,'old-erp-id','Иванов','ivanov','0042',false,now(),now())"#).execute(&mut *pending).await?;
    let worker = db.clone();
    let creation =
        tokio::spawn(
            async move { deliver(&worker, "user.create", json!({"entity":entity()})).await },
        );
    tokio::time::timeout(std::time::Duration::from_secs(5),async {
        loop{
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'INSERT INTO users(erp_id,%')").fetch_one(db).await.unwrap();
            if waiting {break;} tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await?;
    pending.commit().await?;
    creation.await??;
    let rows = stored(db).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], 7);
    assert_eq!(rows[0]["erp_id"], "42");
});
db_case!(conflicting_identity_rows_do_not_merge, EMPLOYEE, |db| {
    sqlx::raw_sql(r#"UPDATE users SET service_number='old-number'; INSERT INTO users(id,erp_id,initial,login,service_number,"createdAt","updatedAt") VALUES(8,'other','Other','Other','0042',now(),now())"#).execute(db).await?;
    let before = stored(db).await?;
    let err = deliver(db, "user.create", json!({"entity":entity()}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Conflicting Board users"));
    assert_eq!(stored(db).await?, before);
});
db_case!(missing_erp_id_before_lookup, "", |db| {
    sqlx::query("ALTER TABLE users RENAME TO unexpected_lookup")
        .execute(db)
        .await?;
    let err = deliver(db, "user.create", json!({"entity":{"tabel":"0042"}}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ERP user id"));
});
