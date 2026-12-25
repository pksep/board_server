use crate::{
    browse::dates,
    http::{ApiError, ApiResult, App, Db, User},
    task_write,
};
use anyhow::{Context, Result, ensure};
use aws_sdk_s3::{
    Client,
    config::{Builder, Credentials, Region},
    presigning::PresigningConfig,
    primitives::ByteStream,
    types::{BucketLocationConstraint, CreateBucketConfiguration},
};
use axum::{
    Extension, Json,
    extract::{Multipart, Path, State},
    http::{HeaderMap, StatusCode},
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{env, time::Duration};
use uuid::Uuid;

#[derive(Clone)]
pub struct Store {
    bucket: String,
    internal: Client,
    public: Client,
    local: Option<Client>,
    public_url: String,
    local_url: Option<String>,
    offline: Vec<String>,
}
const UNAVAILABLE: ApiError = ApiError(
    StatusCode::SERVICE_UNAVAILABLE,
    "Хранилище файлов недоступно",
);
const INVALID: ApiError = ApiError(StatusCode::BAD_REQUEST, "Некорректное вложение");
fn base(s: &str) -> Result<String> {
    let url = Url::parse(s)?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "Invalid MinIO endpoint"
    );
    Ok(url.origin().ascii_serialization())
}
struct Endpoints {
    bucket: String,
    internal_url: String,
    public_url: String,
    local_url: Option<String>,
    offline: Vec<String>,
}

#[cfg(test)]
mod reference;

impl Store {
    pub async fn from_env() -> Result<Option<Self>> {
        if env::var("MINIO_DISABLED").as_deref() == Ok("true") {
            return Ok(None);
        }
        let bucket = env::var("MINIO_BUCKET_NAME")?;
        let creds = Credentials::new(
            env::var("MINIO_ROOT_USER")?,
            env::var("MINIO_ROOT_PASSWORD")?,
            None,
            None,
            "board",
        );
        let path = env::var("MINIO_PATH_STYLE").as_deref() == Ok("true");
        let scheme = if env::var("MINIO_USE_SSL").as_deref() == Ok("true") {
            "https"
        } else {
            "http"
        };
        let internal_url = base(&format!(
            "{scheme}://{}:{}",
            env::var("MINIO_ENDPOINT")?,
            env::var("MINIO_PORT")?
        ))?;
        let public_url = base(&env::var("MINIO_PUBLIC_BASE_URL")?)?;
        let local_url = env::var("MINIO_LOCAL_BASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| base(&s))
            .transpose()?;
        let offline = env::var("ERP_CLIENT_OFFLINE_HOST")
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| {
                let raw = s.trim();
                Url::parse(&if raw.contains("://") {
                    raw.into()
                } else {
                    format!("http://{raw}")
                })
                .ok()?
                .host_str()
                .map(str::to_lowercase)
            })
            .collect();
        Self::connect(
            Endpoints {
                bucket,
                internal_url,
                public_url,
                local_url,
                offline,
            },
            creds,
            path,
        )
        .await
        .map(Some)
    }

    async fn connect(endpoints: Endpoints, creds: Credentials, path: bool) -> Result<Self> {
        let Endpoints {
            bucket,
            internal_url,
            public_url,
            local_url,
            offline,
        } = endpoints;
        let build = |url: &str, region: &str| {
            Client::from_conf(
                Builder::new()
                    .behavior_version_latest()
                    .credentials_provider(creds.clone())
                    .region(Region::new(region.to_string()))
                    .endpoint_url(url)
                    .force_path_style(path)
                    .build(),
            )
        };
        let probe = build(&internal_url, "us-east-1");
        let region = match probe.get_bucket_location().bucket(&bucket).send().await {
            Ok(r) => r
                .location_constraint()
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("us-east-1")
                .to_string(),
            Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) => {
                let region = env::var("MINIO_REGION").unwrap_or_else(|_| "sep-1".into());
                let create = build(&internal_url, &region);
                let mut req = create.create_bucket().bucket(&bucket);
                if region != "us-east-1" {
                    req = req.create_bucket_configuration(
                        CreateBucketConfiguration::builder()
                            .location_constraint(BucketLocationConstraint::from(region.as_str()))
                            .build(),
                    )
                }
                if let Err(error) = req.send().await {
                    // Another replica may have created our bucket after the initial lookup.
                    // Do not accept a name collision with another owner or any other 409.
                    if !error
                        .as_service_error()
                        .is_some_and(|cause| cause.is_bucket_already_owned_by_you())
                    {
                        return Err(error).context("create board storage bucket");
                    }
                    create
                        .head_bucket()
                        .bucket(&bucket)
                        .send()
                        .await
                        .context("verify concurrently created board storage bucket")?;
                }
                region
            }
            Err(e) => return Err(e).context("read board storage bucket region"),
        };
        let internal = build(&internal_url, &region);
        let policy = json!({"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"AWS":["*"]},"Action":["s3:GetObject"],"Resource":[format!("arn:aws:s3:::{bucket}/*")]}]});
        internal
            .put_bucket_policy()
            .bucket(&bucket)
            .policy(policy.to_string())
            .send()
            .await
            .context("configure board file downloads")?;
        Ok(Self {
            bucket,
            internal,
            public: build(&public_url, &region),
            local: local_url.as_ref().map(|s| build(s, &region)),
            public_url,
            local_url,
            offline,
        })
    }
    async fn link(&self, headers: &HeaderMap, key: &str) -> ApiResult<(String, String)> {
        let host = headers
            .get("x-forwarded-host")
            .or_else(|| headers.get("host"))
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.trim().parse::<axum::http::uri::Authority>().ok());
        let (client, url) = if host.is_some_and(|h| {
            self.offline
                .iter()
                .any(|s| s.eq_ignore_ascii_case(h.host()))
        }) {
            (
                self.local.as_ref().ok_or(UNAVAILABLE)?,
                self.local_url.as_ref().ok_or(UNAVAILABLE)?,
            )
        } else {
            (&self.public, &self.public_url)
        };
        let signed = client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .presigned(
                PresigningConfig::expires_in(Duration::from_secs(3600)).map_err(|_| UNAVAILABLE)?,
            )
            .await
            .map_err(|_| UNAVAILABLE)?;
        Ok((
            signed.uri().to_string(),
            format!("{url}/{}/{key}", self.bucket),
        ))
    }
    async fn presigned_upload(&self, headers: &HeaderMap, file: &File) -> ApiResult<Value> {
        let key = format!("task-content/{}.{}", Uuid::new_v4(), file.suffix());
        let (signed, public) = self.link(headers, &key).await?;
        Ok(json!({"objectName":key,"presignedUrl":signed,"publicUrl":public}))
    }
    pub async fn cleanup(self, db: PgPool) {
        loop {
            match self.drain(&db).await {
                Ok(true) => continue,
                Err(e) => eprintln!("Attachment cleanup pending: {e}"),
                _ => (),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    async fn drain(&self, db: &PgPool) -> Result<bool> {
        let mut tx = db.begin().await?;
        let key:Option<String>=sqlx::query_scalar("SELECT object_name FROM board_attachment_removals WHERE retry_at<=now() ORDER BY retry_at LIMIT 1 FOR UPDATE SKIP LOCKED")
            .fetch_optional(&mut *tx).await?;
        let Some(key) = key else { return Ok(false) };
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,11))")
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        let used: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM task_attachments WHERE object_name=$1)")
                .bind(&key)
                .fetch_one(&mut *tx)
                .await?;
        if !used
            && let Err(e) = self
                .internal
                .delete_object()
                .bucket(&self.bucket)
                .key(&key)
                .send()
                .await
        {
            sqlx::query("UPDATE board_attachment_removals SET retry_at=now()+interval '10 seconds' WHERE object_name=$1").bind(&key).execute(&mut *tx).await?;
            tx.commit().await?;
            return Err(e.into());
        }
        sqlx::query("DELETE FROM board_attachment_removals WHERE object_name=$1")
            .bind(key)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }
}
fn store(app: &App) -> ApiResult<&Store> {
    app.store.as_ref().ok_or(UNAVAILABLE)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct File {
    file_name: String,
    mime_type: String,
    size: i32,
    object_name: Option<String>,
}
impl File {
    fn validate(&self) -> ApiResult<()> {
        if self.file_name.is_empty()
            || self.file_name.chars().count() > 255
            || self.mime_type.is_empty()
            || self.mime_type.len() > 255
            || self.size < 0
        {
            return Err(INVALID);
        }
        Ok(())
    }
    fn suffix(&self) -> String {
        std::path::Path::new(&self.file_name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|s| {
                s.len() <= 10 && !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric())
            })
            .map(str::to_lowercase)
            .or_else(|| {
                mime_guess::get_mime_extensions_str(&self.mime_type)
                    .and_then(|s| s.first())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "bin".into())
    }
}
pub async fn presign(
    State(app): Db,
    headers: HeaderMap,
    Json(file): Json<File>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    file.validate()?;
    if file.size == 0 {
        return Err(INVALID);
    }
    Ok((
        StatusCode::CREATED,
        Json(store(&app)?.presigned_upload(&headers, &file).await?),
    ))
}
pub async fn upload(State(app): Db, mut form: Multipart) -> ApiResult<(StatusCode, Json<Value>)> {
    let s = store(&app)?;
    while let Some(f) = form.next_field().await.map_err(|_| INVALID)? {
        if f.name() != Some("document") {
            continue;
        }
        let spec = File {
            file_name: f.file_name().ok_or(INVALID)?.to_owned(),
            mime_type: f
                .content_type()
                .unwrap_or("application/octet-stream")
                .to_owned(),
            size: 0,
            object_name: None,
        };
        let key = format!("{}.{}", Uuid::new_v4(), spec.suffix());
        let data = f.bytes().await.map_err(|_| INVALID)?;
        s.internal
            .put_object()
            .bucket(&s.bucket)
            .key(&key)
            .content_type(spec.mime_type)
            .metadata("hash", format!("{:x}", Sha256::digest(&data)))
            .body(ByteStream::from(data))
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        return Ok((StatusCode::CREATED, Json(json!({"id":key}))));
    }
    Err(INVALID)
}
pub async fn attachment_link(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    headers: HeaderMap,
    Json(file): Json<File>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    file.validate()?;
    let mut db = app.db.begin().await?;
    let _ = task_write::existing(&mut db, id, user.id, false).await?;
    db.commit().await?;
    let key = format!("tasks/{id}/{}.{}", Uuid::new_v4(), file.suffix());
    let (signed, _) = store(&app)?.link(&headers, &key).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"objectName":key,"presignedUrl":signed})),
    ))
}
pub async fn confirm(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    Json(file): Json<File>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    file.validate()?;
    let key = file.object_name.as_deref().ok_or(INVALID)?;
    let name = key
        .strip_prefix(&format!("tasks/{id}/"))
        .filter(|s| {
            !s.contains('/')
                && !s.contains('\\')
                && !s.contains("..")
                && !s.is_empty()
                && key.len() <= 255
        })
        .ok_or(INVALID)?;
    if name.is_empty() {
        return Err(INVALID);
    }
    let s = store(&app)?;
    let mut db = app.db.begin().await?;
    let (ctx, _) = task_write::existing(&mut db, id, user.id, false).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,11))")
        .bind(key)
        .execute(&mut *db)
        .await?;
    let head = s
        .internal
        .head_object()
        .bucket(&s.bucket)
        .key(key)
        .send()
        .await
        .map_err(|e| {
            if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) {
                INVALID
            } else {
                UNAVAILABLE
            }
        })?;
    if head.content_length() != Some(i64::from(file.size)) {
        return Err(INVALID);
    }
    let row:Value=sqlx::query_scalar(r#"WITH added AS(INSERT INTO task_attachments(task_id,file_name,object_name,mime_type,size,uploaded_by_id,"createdAt","updatedAt")
        SELECT $1,$2,$3,$4,$5,$6,now(),now() WHERE NOT EXISTS(SELECT FROM task_attachments WHERE task_id=$1 AND object_name=$3) RETURNING *),
        a AS(SELECT * FROM added UNION ALL SELECT * FROM task_attachments WHERE task_id=$1 AND object_name=$3)
        SELECT jsonb_build_object('id',id,'taskId',task_id,'fileName',file_name,'objectName',object_name,'mimeType',mime_type,'size',size,
        'uploadedById',uploaded_by_id,'createdAt',"createdAt",'updatedAt',"updatedAt") FROM a ORDER BY id LIMIT 1"#)
        .bind(id).bind(&file.file_name).bind(key).bind(&file.mime_type).bind(file.size).bind(user.id).fetch_one(&mut *db).await?;
    let task = task_write::result(&mut db, id, &ctx).await?;
    db.commit().await?;
    app.realtime.board(ctx.board, "task:updated", &task).await;
    Ok((StatusCode::CREATED, Json(dates(row))))
}
pub async fn remove(
    State(app): Db,
    Extension(user): User,
    Path((id, attachment)): Path<(i32, i32)>,
) -> ApiResult<StatusCode> {
    store(&app)?;
    let mut db = app.db.begin().await?;
    let (ctx, _) = task_write::existing(&mut db, id, user.id, false).await?;
    let key: String = sqlx::query_scalar(
        "DELETE FROM task_attachments WHERE id=$1 AND task_id=$2 RETURNING object_name",
    )
    .bind(attachment)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "Вложение не найдено"))?;
    sqlx::query(
        "INSERT INTO board_attachment_removals(object_name) VALUES($1) ON CONFLICT DO NOTHING",
    )
    .bind(key)
    .execute(&mut *db)
    .await?;
    let task = task_write::result(&mut db, id, &ctx).await?;
    db.commit().await?;
    app.realtime.board(ctx.board, "task:updated", &task).await;
    Ok(StatusCode::OK)
}
