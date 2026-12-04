use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};

pub fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().find_map(|s| {
        s.strip_prefix("--")?
            .split_once('=')
            .filter(|(key, _)| *key == name)
            .map(|(_, v)| v)
    })
}
pub async fn seed(db: &PgPool) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"INSERT INTO users(login,service_number,role,initial,"createdAt","updatedAt")
        SELECT 'Admin.A.A','001','admin','Admin Admin Admin',now(),now() WHERE NOT EXISTS(SELECT FROM users)"#).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
pub async fn sync(db: &PgPool, args: &[String]) -> Result<()> {
    let url = flag(args, "url").context("Provide --url=<ERP directory URL>")?;
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut req = http.get(url);
    if let Some(token) = flag(args, "token") {
        req = req.bearer_auth(token)
    }
    let raw: Value = req.send().await?.error_for_status()?.json().await?;
    let rows = raw
        .as_array()
        .or_else(|| raw["rows"].as_array())
        .or_else(|| raw["data"].as_array())
        .context("Expected an ERP directory array")?;
    let mut entries = vec![];
    let mut numbers = HashMap::new();
    let mut ambiguous = HashSet::new();
    for row in rows {
        let erp = match &row["id"] {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => anyhow::bail!("Missing ERP ID"),
        };
        ensure!(erp.parse::<i64>().is_ok_and(|i| i > 0), "Invalid ERP ID");
        let number = row["tabel"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&erp)
            .to_owned();
        if numbers
            .insert(number.clone(), erp.clone())
            .is_some_and(|old| old != erp)
        {
            ambiguous.insert(number.clone());
        }
        entries.push((erp, number, row))
    }
    let dry = args.iter().any(|s| s == "--dry");
    let mut tx = db.begin().await?;
    let (mut created, mut updated, mut skipped, mut conflicts) = (0, 0, 0, 0);
    for (erp, number, row) in entries {
        if ambiguous.contains(&number) {
            conflicts += 1;
            continue;
        }
        for k in [
            format!("board:auth:erp:{erp}"),
            format!("board:auth:tabel:{number}"),
        ] {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                .bind(k)
                .execute(&mut *tx)
                .await?;
        }
        let old: Vec<i32> = sqlx::query_scalar(
            "SELECT id FROM users WHERE erp_id=$1 OR service_number=$2 ORDER BY id FOR UPDATE",
        )
        .bind(&erp)
        .bind(&number)
        .fetch_all(&mut *tx)
        .await?;
        if old.len() > 1 {
            conflicts += 1;
            continue;
        }
        if let Some(&id) = old.first() {
            let n=sqlx::query(r#"UPDATE users SET erp_id=$2,service_number=$3,initial=coalesce(nullif($4::jsonb->>'initial',''),initial),login=coalesce(nullif($4->>'login',''),login),
                image=CASE WHEN $4 ? 'image' THEN $4->>'image' ELSE image END,ban=coalesce(($4->>'ban')::bool,ban),"updatedAt"=now()
                WHERE id=$1 AND (erp_id IS DISTINCT FROM $2 OR service_number IS DISTINCT FROM $3 OR nullif($4->>'initial','') IS NOT NULL AND initial IS DISTINCT FROM $4->>'initial'
                OR nullif($4->>'login','') IS NOT NULL AND login IS DISTINCT FROM $4->>'login' OR $4 ? 'image' AND image IS DISTINCT FROM $4->>'image'
                OR $4 ? 'ban' AND ban IS DISTINCT FROM ($4->>'ban')::bool)"#).bind(id).bind(&erp).bind(&number).bind(row).execute(&mut *tx).await?.rows_affected();
            let banned: bool = sqlx::query_scalar("SELECT ban IS TRUE FROM users WHERE id=$1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
            if banned {
                sqlx::query("DELETE FROM task_assignees WHERE user_id=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            if banned || n != 0 {
                updated += 1
            } else {
                skipped += 1
            }
        } else {
            if dry {
                created += 1;
                continue;
            }
            sqlx::query(r#"INSERT INTO users(erp_id,service_number,initial,login,image,ban,"createdAt","updatedAt") VALUES($1,$2,$3,$4,$5,$6,now(),now())"#)
                .bind(erp).bind(number).bind(row["initial"].as_str().or(row["login"].as_str()).unwrap_or("")).bind(row["login"].as_str().unwrap_or("")).bind(row["image"].as_str()).bind(row["ban"].as_bool().unwrap_or(false)).execute(&mut *tx).await?;
            created += 1;
        }
    }
    if dry {
        tx.rollback().await?
    } else {
        if created + updated > 0 {
            crate::planning::invalidate(&mut tx).await?;
        }
        tx.commit().await?
    }
    println!(
        "{}",
        json!({"created":created,"updated":updated,"skipped":skipped,"conflicts":conflicts,"dryRun":dry})
    );
    ensure!(conflicts == 0, "Conflicting ERP identities");
    Ok(())
}
