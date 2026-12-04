use super::*;
use crate::{auth::Session, reference_db::db_case};
const SETUP: &str = r#"INSERT INTO users(id,login,initial,service_number,"createdAt","updatedAt") VALUES(7,'DA','DA','007',now(),now());
INSERT INTO projects(id,title,prefix,created_by_id,"createdAt","updatedAt") VALUES(42,'A','AAA',7,now(),now());"#;
fn actor() -> Actor {
    Actor {
        session: Session {
            id: 7,
            cookie: None,
            access_token: Some("mcp-token".into()),
        },
        client: "codex".into(),
        scopes: HashSet::from(["projects:create".into()]),
    }
}
const TOOL: &str = "projects_create";
const KEY: &str = "unique-key";
async fn saved(db: &sqlx::PgPool, hash: &str) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO mcp_project_operations(actor_user_id,client_id,tool_name,idempotency_key,request_hash,status,result) VALUES(7,'codex',$1,$2,$3,'completed',$4)").bind(TOOL).bind(KEY).bind(hash).bind(json!({"id":42})).execute(db).await?;
    Ok(())
}
db_case!(first_operation_records_result, SETUP, |db| {
    let value = run_operation(db, &actor(), TOOL, KEY, &json!({"title":"A"}), async {
        Ok((json!({"id":42}), Some(42)))
    })
    .await?;
    assert_eq!(value, json!({"id":42}));
    let row:Value=sqlx::query_scalar("SELECT jsonb_build_object('status',status,'projectId',project_id,'result',result,'error',error) FROM mcp_project_operations WHERE actor_user_id=7 AND client_id='codex' AND tool_name=$1 AND idempotency_key=$2").bind(TOOL).bind(KEY).fetch_one(db).await?;
    assert_eq!(
        row,
        json!({"status":"completed","projectId":42,"result":{"id":42},"error":null})
    );
});
db_case!(completed_operation_replayed, SETUP, |db| {
    saved(db, &format!("{:x}", Sha256::digest(r#"{"title":"A"}"#))).await?;
    let result = run_operation(db, &actor(), TOOL, KEY, &json!({"title":"A"}), async {
        panic!("operation ran twice")
    })
    .await?;
    assert_eq!(result, json!({"id":42}));
});
db_case!(key_reuse_conflicts, SETUP, |db| {
    saved(db, "different").await?;
    let err = run_operation(db, &actor(), TOOL, KEY, &json!({"title":"B"}), async {
        panic!("operation ran despite conflict")
    })
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::CONFLICT);
});
