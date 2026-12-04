use crate::{
    browse::dates,
    http::{ApiError, ApiResult, Db, User},
    planning,
    realtime::Realtime,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
const INVALID: ApiError = ApiError(StatusCode::BAD_REQUEST, "Некорректные данные сотрудника");
const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "Пользователь не найден");
const FIELDS: &str = r#"id,erp_id AS "erpId",initial,login,service_number AS "serviceNumber",image,role,ban,"createdAt","updatedAt""#;

async fn person(db: &mut PgConnection, id: i32) -> ApiResult<Option<Value>> {
    let sql = format!("SELECT to_jsonb(u) FROM (SELECT {FIELDS} FROM users WHERE id=$1) u");
    Ok(sqlx::query_scalar(&sql)
        .bind(id)
        .fetch_optional(db)
        .await?
        .map(dates))
}

pub async fn get(State(app): Db, Path(id): Path<i32>) -> ApiResult<Response> {
    let mut db = app.db.acquire().await?;
    Ok(person(&mut db, id)
        .await?
        .map(|v| Json(v).into_response())
        .unwrap_or_else(|| StatusCode::OK.into_response()))
}

pub async fn unique(State(app): Db, Json(body): Json<Value>) -> ApiResult<(StatusCode, Json<i32>)> {
    let value = body["serviceNumber"].as_str().ok_or(INVALID)?;
    let id = sqlx::query_scalar(
        "SELECT id FROM users WHERE service_number ILIKE $1 ORDER BY id LIMIT 1",
    )
    .bind(value)
    .fetch_optional(&app.db)
    .await?
    .unwrap_or(0);
    Ok((StatusCode::CREATED, Json(id)))
}

pub async fn pagination(
    State(app): Db,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let page = body["page"].as_i64().unwrap_or(1);
    if page < 1 {
        return Err(INVALID);
    }
    let search = format!("%{}%", body["searchSring"].as_str().unwrap_or(""));
    let ban = body["ban"].as_bool().unwrap_or(false);
    let ids = if body["ids"].is_null() {
        vec![]
    } else {
        serde_json::from_value::<Vec<i32>>(body["ids"].clone()).map_err(|_| INVALID)?
    };
    let columns = if body["light"] == true {
        r#"id,initial,login,service_number AS "serviceNumber",ban"#
    } else {
        FIELDS
    };
    let sql = format!(
        r#"WITH filtered AS MATERIALIZED (SELECT {columns} FROM users WHERE ban=$1 AND (service_number ILIKE $2 OR initial ILIKE $2 OR login ILIKE $2)
        AND (cardinality($3::int[])=0 OR id=ANY($3))), page AS (SELECT * FROM filtered ORDER BY "serviceNumber",id LIMIT 20 OFFSET $4)
        SELECT (SELECT count(*) FROM filtered),coalesce(jsonb_agg(to_jsonb(page) ORDER BY "serviceNumber",id),'[]') FROM page"#
    );
    let (count, rows): (i64, Value) = sqlx::query_as(&sql)
        .bind(ban)
        .bind(search)
        .bind(ids)
        .bind((page - 1).saturating_mul(20))
        .fetch_one(&app.db)
        .await?;
    let rows = rows
        .as_array()
        .into_iter()
        .flatten()
        .cloned()
        .map(dates)
        .collect::<Vec<_>>();
    Ok((
        StatusCode::CREATED,
        Json(json!({"count":count,"rows":rows})),
    ))
}

fn id(v: &Value) -> ApiResult<i32> {
    v.as_i64()
        .and_then(|i| i32::try_from(i).ok())
        .filter(|&i| i > 0)
        .ok_or(INVALID)
}

async fn save(db: &PgPool, body: &Value, create: bool) -> ApiResult<Value> {
    let number = body["serviceNumber"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(INVALID)?;
    let mut tx = db.begin().await?;
    let initial = body["initial"].as_str();
    let login = body["login"].as_str();
    let role = body["role"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("-");
    let image = body["image"].as_str();
    let uid = if create {
        sqlx::query_scalar(r#"INSERT INTO users(service_number,initial,login,image,role,ban,"createdAt","updatedAt")
            VALUES($1,$2,$3,$4,$5,false,now(),now()) ON CONFLICT(service_number) DO NOTHING RETURNING id"#)
            .bind(number).bind(initial.ok_or(INVALID)?).bind(login.ok_or(INVALID)?).bind(image).bind(role).fetch_optional(&mut *tx).await?
            .ok_or(ApiError(StatusCode::BAD_REQUEST,"Табельный номер не может повторяться"))?
    } else {
        let uid = id(&body["id"])?;
        let result=sqlx::query(r#"UPDATE users SET service_number=$2,initial=coalesce($3,initial),login=coalesce($4,login),
            image=CASE WHEN $5 THEN $6 ELSE image END,role=CASE WHEN $7 THEN $8 ELSE role END,"updatedAt"=now() WHERE id=$1"#)
            .bind(uid).bind(number).bind(initial).bind(login).bind(body.get("image").is_some()).bind(image).bind(body.get("role").is_some()).bind(role).execute(&mut *tx).await?;
        if result.rows_affected() == 0 {
            return Err(MISSING);
        }
        uid
    };
    let row = person(&mut tx, uid).await?.ok_or(MISSING)?;
    tx.commit().await?;
    Ok(row)
}

pub async fn create(
    State(app): Db,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    Ok((StatusCode::CREATED, Json(save(&app.db, &body, true).await?)))
}
pub async fn update(
    State(app): Db,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    Ok((
        StatusCode::CREATED,
        Json(save(&app.db, &body, false).await?),
    ))
}

async fn clear_assignments(db: &mut PgConnection, id: i32) -> Result<(), sqlx::Error> {
    let deleted = sqlx::query("DELETE FROM task_assignees WHERE user_id=$1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    if deleted.rows_affected() > 0 {
        planning::invalidate(db).await?;
    }
    Ok(())
}

pub async fn ban(State(app): Db, Json(body): Json<Value>) -> ApiResult<(StatusCode, Json<Value>)> {
    let uid = id(&body["userId"])?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('board_active_administrators'))")
        .execute(&mut *tx)
        .await?;
    let (banned, admin) = sqlx::query_as::<_, (bool, bool)>(
        "SELECT ban IS TRUE,role IS NOT DISTINCT FROM 'admin' FROM users WHERE id=$1 FOR UPDATE",
    )
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(MISSING)?;
    if !banned
        && admin
        && sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM users WHERE ban=false AND role='admin'",
        )
        .fetch_one(&mut *tx)
        .await?
            <= 1
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Нельзя заблокировать последнего администратора",
        ));
    }
    sqlx::query(r#"UPDATE users SET ban=$2,"updatedAt"=now() WHERE id=$1"#)
        .bind(uid)
        .bind(!banned)
        .execute(&mut *tx)
        .await?;
    if !banned {
        clear_assignments(&mut tx, uid).await?;
    }
    let data = person(&mut tx, uid).await?.ok_or(MISSING)?;
    tx.commit().await?;
    app.realtime.availability(uid, !banned).await;
    Ok((StatusCode::CREATED, Json(data)))
}

pub async fn list(State(app): Db, Extension(user): User) -> ApiResult<Json<Vec<Value>>> {
    refresh_directory(
        &app.auth,
        &app.directory_refresh,
        user.access_token.as_deref(),
        async |rows| sync_directory(&app.db, rows).await,
    )
    .await;
    Ok(Json(sqlx::query_scalar(r#"SELECT jsonb_build_object('id',id,'login',login,'serviceNumber',service_number,'initial',initial,'image',image)
        FROM users WHERE ban=false ORDER BY login,id"#).fetch_all(&app.db).await?))
}

#[cfg(test)]
mod directory_reference;

async fn refresh_directory(
    auth: &crate::auth::Auth,
    refreshed: &tokio::sync::Mutex<Option<std::time::Instant>>,
    token: Option<&str>,
    persist: impl AsyncFnOnce(Vec<Value>) -> ApiResult<()>,
) {
    let Some(token) = token.filter(|s| !s.is_empty()) else {
        return;
    };
    let mut last = refreshed.lock().await;
    if last.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(60)) {
        return;
    }
    let result = async {
        let Some(snapshot) = auth.directory(token).await? else {
            return Ok(());
        };
        persist(directory_rows(snapshot)?).await?;
        *last = Some(std::time::Instant::now());
        Ok::<_, ApiError>(())
    }
    .await;
    if result.is_err() {
        eprintln!("ERP directory refresh unavailable");
    }
}

fn directory_rows(entries: Value) -> ApiResult<Vec<Value>> {
    let rows = entries.as_array().ok_or(INVALID)?;
    let mut ids = std::collections::HashSet::new();
    let mut numbers = std::collections::HashSet::new();
    let mut active = Vec::new();
    for row in rows {
        let erp = if let Some(s) = row["id"].as_str().filter(|s| {
            !s.starts_with('0') && !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
        }) {
            s.to_owned()
        } else {
            row["id"]
                .as_u64()
                .filter(|i| (1..=9007199254740991).contains(i))
                .ok_or(INVALID)?
                .to_string()
        };
        let field = |k: &str| row[k].as_str().map(str::trim).filter(|v| !v.is_empty());
        let number = field("tabel").ok_or(INVALID)?;
        let login = field("login").ok_or(INVALID)?;
        if !ids.insert(erp.clone())
            || !numbers.insert(number)
            || row.get("ban").is_some_and(|v| !v.is_boolean())
            || row.get("initial").is_some_and(|v| !v.is_string())
            || row
                .get("image")
                .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            return Err(INVALID);
        }
        if row["ban"] == true {
            continue;
        }
        let mut entry = json!({"id":row["id"],"tabel":number,"login":login});
        for key in ["initial", "image", "ban"] {
            if let Some(v) = row.get(key) {
                entry[key] = v.clone();
            }
        }
        active.push(entry);
    }
    Ok(active)
}

async fn sync_directory(db: &PgPool, rows: Vec<Value>) -> ApiResult<()> {
    let mut tx = db.begin().await?;
    for row in rows {
        let erp = row["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| row["id"].to_string());
        let field = |k: &str| row[k].as_str().map(str::trim).filter(|v| !v.is_empty());
        let number = field("tabel").ok_or(INVALID)?;
        let login = field("login").ok_or(INVALID)?;
        sqlx::query(r#"INSERT INTO users(erp_id,service_number,initial,login,image,ban,role,"createdAt","updatedAt")
            SELECT $1,$2,$3,$4,$5,false,'-',now(),now() WHERE NOT EXISTS(SELECT FROM users WHERE erp_id=$1 OR service_number=$2)
            ON CONFLICT DO NOTHING"#).bind(erp).bind(number).bind(field("initial").unwrap_or("User")).bind(login).bind(field("image")).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn event(db: &PgPool, rt: &Realtime, key: &str, envelope: Value) -> anyhow::Result<()> {
    apply_event(db, key, envelope, async |id, ban| {
        rt.availability(id, ban).await
    })
    .await
}

#[cfg(test)]
mod event_reference;

async fn apply_event(
    db: &PgPool,
    key: &str,
    envelope: Value,
    after_commit: impl AsyncFnOnce(i32, bool),
) -> anyhow::Result<()> {
    let body = envelope
        .get("data")
        .filter(|v| !v.is_null())
        .unwrap_or(&envelope);
    let entity = &body["entity"];
    let erp = match &entity["id"] {
        Value::String(s) if !s.trim().is_empty() => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => anyhow::bail!("User event must contain an ERP user id"),
    };
    let mut fields = json!({});
    let kind = key.rsplit('.').next().unwrap_or("");
    if kind == "create" {
        for (target, aliases) in [
            ("initial", &["initials", "initial", "nickname"][..]),
            ("login", &["nickname", "login"]),
            ("image", &["avatarUrl", "image"]),
            ("role", &["role"]),
        ] {
            if let Some(v) = aliases
                .iter()
                .find_map(|k| entity[k].as_str().map(str::trim).filter(|s| !s.is_empty()))
            {
                fields[target] = json!(v);
            }
        }
        let number = [
            &entity["ex"]["tabel"],
            &entity["tabel"],
            &entity["serviceNumber"],
        ]
        .iter()
        .find_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or(&erp);
        fields["serviceNumber"] = json!(number);
        if let Some(b) = entity["ban"]
            .as_bool()
            .or_else(|| entity["banned"].as_bool())
        {
            fields["ban"] = json!(b);
        }
    } else if kind == "change" {
        if let Some(changes) = entity
            .get("changedFields")
            .or_else(|| entity.get("changeFields"))
            .filter(|v| !v.is_null())
        {
            for change in changes
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("invalid field list"))?
            {
                let dest = match change["fieldName"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("invalid field in ERP user change"))?
                {
                    "initials" | "initial" => "initial",
                    "nickname" | "login" => "login",
                    "avatarUrl" | "image" => "image",
                    "role" => "role",
                    "tabel" | "serviceNumber" => "serviceNumber",
                    "ban" => "ban",
                    _ => continue,
                };
                let val = &change["currentValue"];
                if dest == "ban" {
                    if val.is_boolean() {
                        fields[dest] = val.clone();
                    }
                } else if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    fields[dest] = json!(s);
                }
            }
        }
    } else if kind == "delete" {
        fields["ban"] = json!(true);
    } else if kind == "ban" {
        fields["ban"] = json!(
            entity["banned"]
                .as_bool()
                .or_else(|| entity["ban"].as_bool())
                .ok_or_else(|| anyhow::anyhow!("invalid ERP user event"))?
        );
    } else {
        return Ok(());
    }
    for attempt in 0..2 {
        let mut tx = db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("board:auth:erp:{erp}"))
            .execute(&mut *tx)
            .await?;
        if let Some(number) = fields["serviceNumber"].as_str() {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                .bind(format!("board:auth:tabel:{number}"))
                .execute(&mut *tx)
                .await?;
        }
        let rows=sqlx::query_as::<_,(i32,bool)>("SELECT id,ban IS TRUE FROM users WHERE erp_id=$1 OR ($3 AND service_number=$2) ORDER BY id FOR UPDATE")
        .bind(&erp).bind(fields["serviceNumber"].as_str()).bind(kind=="create").fetch_all(&mut *tx).await?;
        if rows.len() > 1 {
            anyhow::bail!("Conflicting Board users");
        }
        let Some(&(uid, was_banned)) = rows.first() else {
            if kind == "create" {
                let inserted = sqlx::query(r#"INSERT INTO users(erp_id,service_number,initial,login,image,role,ban,"createdAt","updatedAt")
                VALUES($1,$2,$3,$4,$5,$6,$7,now(),now()) ON CONFLICT DO NOTHING"#)
                .bind(&erp).bind(fields["serviceNumber"].as_str()).bind(fields["initial"].as_str().unwrap_or("User"))
                .bind(fields["login"].as_str().map(str::to_owned).unwrap_or_else(||format!("user-{erp}")))
                .bind(fields["image"].as_str()).bind(fields["role"].as_str().unwrap_or("-")).bind(fields["ban"].as_bool().unwrap_or(false)).execute(&mut *tx).await?;
                if inserted.rows_affected() == 0 {
                    tx.rollback().await?;
                    if attempt == 0 {
                        continue;
                    }
                    anyhow::bail!("Conflicting Board users");
                }
            }
            tx.commit().await?;
            return Ok(());
        };
        let old = person(&mut tx, uid).await?.ok_or(MISSING)?;
        let changed = old["erpId"] != erp
            || fields
                .as_object()
                .unwrap()
                .iter()
                .any(|(k, v)| old[k] != *v);
        let banned = fields["ban"].as_bool().unwrap_or(was_banned);
        if changed {
            sqlx::query(r#"UPDATE users SET erp_id=$2,service_number=coalesce($3,service_number),initial=coalesce($4,initial),login=coalesce($5,login),
            image=coalesce($6,image),role=coalesce($7,role),ban=$8,"updatedAt"=now() WHERE id=$1"#)
            .bind(uid).bind(&erp).bind(fields["serviceNumber"].as_str()).bind(fields["initial"].as_str()).bind(fields["login"].as_str())
            .bind(fields["image"].as_str()).bind(fields["role"].as_str()).bind(banned).execute(&mut *tx).await?;
        }
        if banned && (changed || kind == "delete" || kind == "ban") {
            clear_assignments(&mut tx, uid).await?;
        }
        tx.commit().await?;
        if changed && (kind != "create" || banned || was_banned != banned) {
            after_commit(uid, banned).await;
        }
        return Ok(());
    }
    anyhow::bail!("Conflicting Board users")
}
