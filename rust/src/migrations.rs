use anyhow::{Context, Result, ensure};
use sqlx::{Connection, PgConnection};
use std::collections::HashSet;

#[cfg(test)]
mod reference;

struct Migration {
    name: &'static str,
    up: &'static str,
    down: &'static str,
}

macro_rules! migration {
    ($stem:literal) => {
        Migration {
            // Existing installations track these historical identifiers in SequelizeMeta.
            name: concat!($stem, ".js"),
            up: include_str!(concat!("../migrations/", $stem, ".up.sql")),
            down: include_str!(concat!("../migrations/", $stem, ".down.sql")),
        }
    };
}

const MIGRATIONS: &[Migration] = &[
    migration!("20260723185000-create-activity-events"),
    migration!("20260724220000-create-mcp-project-operations"),
    migration!("20260819170000-add-project-member-order"),
    migration!("20260929120000-add-task-custom-attributes"),
    migration!("20260930120000-create-task-time-entries"),
    migration!("20261005120000-add-column-status"),
    migration!("20261008120000-create-activity-event-recipients"),
    migration!("20261013120000-add-board-members"),
    migration!("20261013130000-add-column-move-permission"),
    migration!("20261014150000-add-task-linked-entity"),
    migration!("20261016120000-add-task-controllers"),
    migration!("20261020120000-add-project-attribute-permissions"),
    migration!("20261021160000-restore-missing-task-controllers"),
    migration!("20261103120000-add-board-read-indexes"),
    migration!("20261105120000-add-task-responsibles-and-time-norm"),
    migration!("20261105121000-merge-completed-and-review-column-statuses"),
    migration!("20261113120000-standalone-time-entries"),
    migration!("20261116120000-add-project-show-in-production"),
    migration!("20261117120000-add-project-production-visibility"),
    migration!("20261120120000-personal-production-dates"),
    migration!("20261123120000-add-task-activity-lookup-index"),
    migration!("20261125120000-add-project-task-permissions"),
    Migration {
        name: "20261125120000-repair-task-activity-lookup-index.js",
        up: include_str!("../migrations/20261123120000-add-task-activity-lookup-index.up.sql"),
        down: "", // The original migration owns the repaired index.
    },
    migration!("20261127120000-task-start-date-revision"),
    migration!("20261201120000-add-production-in-progress-columns"),
    migration!("20261201180000-add-task-notification-kind"),
    Migration {
        name: "20261202120000-board-planning-outbox",
        up: include_str!("../migrations/20261202120000-board-planning-outbox.up.sql"),
        down: include_str!("../migrations/20261202120000-board-planning-outbox.down.sql"),
    },
    Migration {
        name: "20261202123000-attachment-removals",
        up: include_str!("../migrations/20261202123000-attachment-removals.up.sql"),
        down: include_str!("../migrations/20261202123000-attachment-removals.down.sql"),
    },
    Migration {
        name: "20261207120000-task-activity-postgres15-compat",
        up: include_str!("../migrations/20261123120000-add-task-activity-lookup-index.up.sql"),
        down: "", // Keep the compatible conversion used by live reads.
    },
    Migration {
        name: "20261225150000-add-active-task-number-index",
        up: include_str!("../migrations/20261225150000-add-active-task-number-index.up.sql"),
        down: include_str!("../migrations/20261225150000-add-active-task-number-index.down.sql"),
    },
];

pub async fn run(url: &str, action: &str, target: Option<&str>) -> Result<()> {
    ensure!(
        matches!(action, "up" | "down" | "status"),
        "Expected migrate up, down or status"
    );
    let selected = target
        .map(|name| {
            MIGRATIONS
                .iter()
                .find(|m| m.name == name || m.name.trim_end_matches(".js") == name)
                .with_context(|| format!("Unknown migration {name}"))
        })
        .transpose()?;
    // A dedicated connection owns the same lock as the old migrator through concurrent index builds.
    let mut db = PgConnection::connect(url).await?;
    sqlx::query("SET search_path TO public")
        .execute(&mut db)
        .await?;
    // A waiting SQL statement keeps a snapshot that CREATE INDEX CONCURRENTLY
    // may need to finish. Wait between statements, outside any transaction.
    while !sqlx::query_scalar::<_, bool>(
        "SELECT pg_try_advisory_lock(hashtext('board_schema_migrations'))",
    )
    .fetch_one(&mut db)
    .await?
    {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let has_ledger: bool =
        sqlx::query_scalar("SELECT to_regclass('public.\"SequelizeMeta\"') IS NOT NULL")
            .fetch_one(&mut db)
            .await?;
    let executed: HashSet<String> = if has_ledger {
        sqlx::query_scalar(r#"SELECT name FROM "SequelizeMeta""#)
            .fetch_all(&mut db)
            .await?
            .into_iter()
            .collect()
    } else {
        HashSet::new()
    };
    if action == "status" {
        for m in MIGRATIONS {
            println!(
                "{} {}",
                if executed.contains(m.name) {
                    "applied"
                } else {
                    "pending"
                },
                m.name
            );
        }
        return Ok(());
    }
    if action == "up" {
        let mut tx = db.begin().await?;
        let empty:bool=sqlx::query_scalar(r#"SELECT NOT EXISTS(SELECT FROM pg_tables WHERE schemaname='public' AND tablename <> 'SequelizeMeta')"#).fetch_one(&mut *tx).await?;
        if empty {
            ensure!(
                executed.is_empty(),
                "Migration history exists on an empty database"
            );
            sqlx::raw_sql(include_str!("../migrations/base.sql"))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            r#"CREATE TABLE IF NOT EXISTS "SequelizeMeta" (name varchar(255) PRIMARY KEY)"#,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        for m in MIGRATIONS
            .iter()
            .filter(|m| !executed.contains(m.name) && selected.is_none_or(|s| s.name == m.name))
        {
            apply(&mut db, m, true)
                .await
                .with_context(|| format!("Applying {}", m.name))?;
        }
    } else {
        let m = selected
            .or_else(|| MIGRATIONS.iter().rev().find(|m| executed.contains(m.name)))
            .context("No migration to revert")?;
        ensure!(executed.contains(m.name), "Migration has not been applied");
        apply(&mut db, m, false)
            .await
            .with_context(|| format!("Reverting {}", m.name))?;
    }
    db.close().await?;
    Ok(())
}

async fn apply(db: &mut PgConnection, m: &Migration, up: bool) -> Result<()> {
    let sql = if up { m.up } else { m.down };
    let activity = m.name == "20261123120000-add-task-activity-lookup-index.js"
        || m.name == "20261125120000-repair-task-activity-lookup-index.js"
        || m.name == "20261207120000-task-activity-postgres15-compat";
    let concurrent = m.name.starts_with("20261103120000-")
        || m.name == "20261225150000-add-active-task-number-index"
        || activity;
    if activity {
        // Existing installations may have recorded the original, unsafe build.
        // Run function DDL and concurrent index DDL as separate statements.
        sqlx::raw_sql(sql).execute(&mut *db).await?;
        if up {
            let existing = sqlx::query_as::<_, (bool, String)>(
                "SELECT indisvalid,pg_get_indexdef(indexrelid) FROM pg_index
                 WHERE indexrelid=to_regclass('public.activity_events_task_lookup_idx')",
            )
            .fetch_optional(&mut *db)
            .await?;
            if existing.is_some_and(|(valid, definition)| {
                !valid || !definition.contains("activity_task_entity_id")
            }) {
                sqlx::query("DROP INDEX CONCURRENTLY public.activity_events_task_lookup_idx")
                    .execute(&mut *db)
                    .await?;
            }
            sqlx::query(
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS activity_events_task_lookup_idx
                 ON public.activity_events (public.activity_task_entity_id(entity_id),id)
                 WHERE entity_type='task'",
            )
            .execute(&mut *db)
            .await?;
        }
    } else if concurrent {
        for statement in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if up {
                let name = statement.split('"').nth(1).context("Missing index name")?;
                let invalid = sqlx::query_scalar::<_, bool>(
                    "SELECT NOT indisvalid FROM pg_index WHERE indexrelid=to_regclass($1)",
                )
                .bind(format!("public.{name}"))
                .fetch_optional(&mut *db)
                .await?;
                if invalid == Some(true) {
                    sqlx::query(&format!(r#"DROP INDEX CONCURRENTLY "public"."{name}""#))
                        .execute(&mut *db)
                        .await?;
                }
            }
            sqlx::query(statement).execute(&mut *db).await?;
        }
    }
    let mut tx = db.begin().await?;
    if !concurrent {
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
    }
    let record = if up {
        r#"INSERT INTO "SequelizeMeta" (name) VALUES($1)"#
    } else {
        r#"DELETE FROM "SequelizeMeta" WHERE name=$1"#
    };
    sqlx::query(record).bind(m.name).execute(&mut *tx).await?;
    tx.commit().await?;
    println!("{} {}", if up { "Applied" } else { "Reverted" }, m.name);
    Ok(())
}
