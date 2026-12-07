use std::{env, time::Duration};

use axum::http::{HeaderMap, StatusCode, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

use crate::http::{ApiError, ApiResult};

#[derive(Clone)]
pub struct Auth {
    pub(crate) client: reqwest::Client,
    central: Option<String>,
    pub(crate) erp: Option<String>,
    origin: Option<String>,
    key: Option<String>,
    local_dev: bool,
}

#[derive(Clone)]
pub struct Session {
    pub id: i32,
    pub cookie: Option<String>,
    pub access_token: Option<String>,
}

fn setting(key: &str) -> Option<String> {
    env::var(key).ok().filter(|s| !s.is_empty())
}

fn unauthorized() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "Invalid or expired token")
}

fn unavailable() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Authentication service unavailable",
    )
}

// JavaScript encodeURIComponent, used by the ERP cookie transport.
pub(crate) fn encode_cookie_component(value: &str) -> percent_encoding::PercentEncode<'_> {
    const RESERVED: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    percent_encoding::utf8_percent_encode(value, RESERVED)
}

pub(crate) fn cookie_values(headers: &HeaderMap, name: &str) -> Vec<String> {
    let mut values = Vec::new();
    for line in headers.get_all(header::COOKIE) {
        for pair in line.to_str().unwrap_or("").split(';') {
            if let Some((key, raw)) = pair.trim().split_once('=')
                && key == name
                && !raw.is_empty()
            {
                let value = percent_decode_str(raw.trim_matches('"'))
                    .decode_utf8_lossy()
                    .into_owned();
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        }
    }
    values
}

pub(crate) fn candidates(
    headers: &HeaderMap,
    parsed_access_cookie: Option<&str>,
) -> ApiResult<Vec<String>> {
    if headers.contains_key(header::AUTHORIZATION) {
        let mut auth = headers.get_all(header::AUTHORIZATION).iter();
        let value = auth
            .next()
            .and_then(|v| v.to_str().ok())
            .ok_or_else(unauthorized)?;
        if value.trim() != value {
            return Err(unauthorized());
        }
        let mut parts = value.split_ascii_whitespace();
        let token = match (parts.next(), parts.next(), parts.next()) {
            (Some(scheme), Some(token), None) if scheme.eq_ignore_ascii_case("bearer") => token,
            _ => return Err(unauthorized()),
        };
        if auth.next().is_some() || token.len() > 16384 {
            return Err(unauthorized());
        }
        return Ok(vec![token.to_owned()]);
    }
    let values = if headers.contains_key(header::COOKIE) {
        cookie_values(headers, "access_token")
    } else {
        parsed_access_cookie
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .into_iter()
            .collect()
    };
    if values.len() > 8 || values.iter().any(|v| v.len() > 16384) {
        return Err(unauthorized());
    }
    Ok(values)
}

#[cfg(test)]
mod candidate_reference;

#[cfg(test)]
mod environment_reference;
#[cfg(test)]
mod response_reference;

fn central_token(token: &str) -> bool {
    token
        .split('.')
        .next()
        .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| v["alg"] == "RS256" && v["kid"].is_string())
}

fn possible_jwt(token: &str) -> bool {
    let mut segments = token.split('.');
    let valid = (0..3).all(|_| {
        segments.next().is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        })
    });
    valid && segments.next().is_none()
}

fn session_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn user_payload(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<i32,_>("id"),"erpId":row.get::<Option<String>,_>("erp_id"),
        "login":row.get::<String,_>("login"),"serviceNumber":row.get::<String,_>("service_number"),
        "initial":row.get::<String,_>("initial"),"role":row.get::<Option<String>,_>("role")})
}

impl Auth {
    #[cfg(test)]
    pub(crate) fn isolated(central: Option<String>, erp: Option<String>, key: &str) -> Self {
        Self {
            client: Self::http_client().unwrap(),
            central,
            erp,
            origin: None,
            key: Some(key.into()),
            local_dev: false,
        }
    }

    pub(crate) fn selected_session(id: i32, token: String, board: &[String]) -> Session {
        Session {
            id,
            access_token: Some(token),
            cookie: (!board.is_empty())
                .then(|| "board_token=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax".into()),
        }
    }

    #[cfg(test)]
    pub(crate) fn development_fixture(mut self) -> Self {
        self.local_dev = true;
        self
    }
    pub fn central_enabled(&self) -> bool {
        self.central.is_some()
    }

    pub async fn socket_session(&self, db: &PgPool, headers: &HeaderMap) -> ApiResult<Session> {
        if self.central_enabled() {
            return self.session(db, headers).await;
        }
        let board = cookie_values(headers, "board_token");
        let erp = cookie_values(headers, "access_token");
        if self.local_dev && board.is_empty() && erp.is_empty() {
            return Ok(Session {
                id: 1,
                cookie: None,
                access_token: None,
            });
        }
        let token = erp.first().ok_or_else(unauthorized)?;
        let claims = self.local_claims(board.first().ok_or_else(unauthorized)?)?;
        if claims["erpTokenHash"] != session_hash(token) {
            return Err(unauthorized());
        }
        let id = claims["id"]
            .as_i64()
            .and_then(|i| i32::try_from(i).ok())
            .filter(|i| *i > 0)
            .ok_or_else(unauthorized)?;
        let enabled: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM users WHERE id=$1 AND ban IS NOT TRUE)")
                .bind(id)
                .fetch_one(db)
                .await?;
        if !enabled {
            return Err(unauthorized());
        }
        Ok(Session {
            id,
            cookie: None,
            access_token: Some(token.clone()),
        })
    }
    pub(crate) async fn revalidate_socket(
        &self,
        db: &PgPool,
        session: &Session,
        headers: &HeaderMap,
    ) -> ApiResult<i32> {
        if !self.central_enabled() {
            return Ok(self.socket_session(db, headers).await?.id);
        }
        let token = session.access_token.as_deref().ok_or_else(unauthorized)?;
        let central = central_token(token);
        let user = sync_user(db, self.verify(token, central).await?, central).await?;
        i32::try_from(user["id"].as_i64().ok_or_else(unavailable)?).map_err(|_| unavailable())
    }

    pub async fn permissions(
        &self,
        session: &Session,
        delegated: bool,
    ) -> ApiResult<Vec<(String, String)>> {
        let token = session
            .access_token
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(unauthorized)?;
        let base = self
            .erp
            .as_deref()
            .ok_or_else(unavailable)?
            .trim_end_matches('/');
        let sep = if base.ends_with("/api") { "" } else { "/api" };
        let cookie = encode_cookie_component(token);
        let request = self.client.get(format!("{base}{sep}/authorization/me"));
        let request = if delegated {
            request.bearer_auth(token)
        } else {
            request.header(header::COOKIE, format!("access_token={cookie}"))
        };
        let response = request
            .header("compress", "no-compress")
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| unavailable())?;
        match response.status() {
            StatusCode::UNAUTHORIZED => return Err(unauthorized()),
            StatusCode::FORBIDDEN => {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    "Нет доступа к учёту времени",
                ));
            }
            status if !status.is_success() => return Err(unavailable()),
            _ => (),
        }
        #[derive(serde::Deserialize)]
        struct Grant {
            resource_code: String,
            action: String,
        }
        #[derive(serde::Deserialize)]
        struct Matrix {
            permissions: Vec<Grant>,
        }
        let matrix = response.json::<Matrix>().await.map_err(|_| unavailable())?;
        Ok(matrix
            .permissions
            .into_iter()
            .map(|p| (p.resource_code, p.action))
            .collect())
    }

    pub async fn directory(&self, token: &str) -> ApiResult<Option<Value>> {
        let Some(base) = self.erp.as_deref() else {
            return Ok(None);
        };
        let base = base.trim_end_matches('/');
        let prefix = if base.ends_with("/api") { "" } else { "/api" };
        let cookie = encode_cookie_component(token);
        let result = self
            .client
            .get(format!("{base}{prefix}/users/list/true/false"))
            .header(header::COOKIE, format!("access_token={cookie}"))
            .header("compress", "no-compress")
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| unavailable())?
            .error_for_status()
            .map_err(|_| unavailable())?
            .json()
            .await
            .map_err(|_| unavailable())?;
        Ok(Some(result))
    }
    fn http_client() -> reqwest::Result<reqwest::Client> {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
    }

    #[cfg(test)]
    pub(crate) fn with_test_erp(erp: String) -> Self {
        Self {
            central: None,
            erp: Some(erp),
            key: None,
            local_dev: false,
            origin: None,
            client: Self::http_client().unwrap(),
        }
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let central = setting("AUTH_SERVICE_URL");
        let local_dev = setting("APPLICATION_TYPE").as_deref() == Some("development")
            && matches!(
                setting("HOST").as_deref(),
                Some("localhost" | "127.0.0.1" | "::1")
            );
        let key = setting("PRIVATE_KEY").or_else(|| local_dev.then(|| "board_secret_key".into()));
        anyhow::ensure!(
            central.is_some() || key.is_some(),
            "PRIVATE_KEY is required for legacy authentication"
        );
        Ok(Self {
            central,
            erp: setting("ERP_API_URL"),
            key,
            local_dev,
            origin: setting("ERP_CLIENT_OFFLINE_HOST")
                .and_then(|s| {
                    s.split(',')
                        .map(str::trim)
                        .find(|v| !v.is_empty() && *v != "*")
                        .map(str::to_owned)
                })
                .map(|s| {
                    reqwest::Url::parse(&if s.contains("://") {
                        s
                    } else {
                        format!("http://{s}")
                    })
                })
                .transpose()?
                .map(|url| url.origin().ascii_serialization()),
            client: Self::http_client()?,
        })
    }

    async fn verify(&self, token: &str, central: bool) -> ApiResult<Value> {
        if token.is_empty() || token.len() > 16384 {
            return Err(unauthorized());
        }
        let request = if central {
            let base = self
                .central
                .as_deref()
                .ok_or_else(unavailable)?
                .trim_end_matches('/');
            self.client
                .post(format!("{base}/auth/introspect"))
                .json(&json!({"token":token,"audience":"board"}))
        } else {
            let base = self
                .erp
                .as_deref()
                .ok_or_else(unavailable)?
                .trim_end_matches('/');
            let suffix = if base.ends_with("/api") {
                "/auth/check"
            } else {
                "/api/auth/check"
            };
            let mut request = self
                .client
                .post(format!("{base}{suffix}"))
                .json(&json!({"token":token}));
            if let Some(origin) = &self.origin {
                request = request.header(header::ORIGIN, origin);
            }
            request
        };
        let response = request.send().await.map_err(|_| unavailable())?;
        Self::verified_response(response, central).await
    }

    async fn verified_response(response: reqwest::Response, central: bool) -> ApiResult<Value> {
        let status = response.status();
        if !central && status == StatusCode::UNAUTHORIZED {
            return Err(unauthorized());
        }
        if central && status != StatusCode::OK {
            return Err(unavailable());
        }
        let body: Value = response.json().await.map_err(|_| unavailable())?;
        let valid = &body[if central { "active" } else { "ok" }];
        if valid == false {
            return Err(unauthorized());
        }
        if !status.is_success() || valid != true {
            return Err(unavailable());
        }
        let mut user = body["user"].clone();
        external_id(&user)?;
        if central {
            user["ban"] = json!(false);
        }
        if user["ban"] == true {
            return Err(unauthorized());
        }
        Ok(user)
    }

    fn local_claims(&self, token: &str) -> ApiResult<Value> {
        let key = self.key.as_ref().ok_or_else(unavailable)?;
        let mut validation = Validation::new(Algorithm::HS256);
        validation.algorithms = vec![Algorithm::HS256, Algorithm::HS384, Algorithm::HS512];
        validation.required_spec_claims.clear();
        validation.leeway = 0;
        validation.validate_nbf = true;
        validation.validate_aud = false;
        jsonwebtoken::decode::<Value>(
            token,
            &DecodingKey::from_secret(key.as_bytes()),
            &validation,
        )
        .map(|token| token.claims)
        .map_err(|_| unauthorized())
    }

    pub async fn check(&self, db: &PgPool, token: &str) -> ApiResult<Value> {
        let user = if self.central.is_some() {
            let central = central_token(token);
            sync_user(db, self.verify(token, central).await?, central).await?
        } else {
            self.local_claims(token)?
        };
        Ok(json!({"ok":true,"user":user}))
    }

    pub async fn session(&self, db: &PgPool, headers: &HeaderMap) -> ApiResult<Session> {
        let board = cookie_values(headers, "board_token");
        let (user, cookie, access_token) = if self.central.is_some() {
            let mut verified = None;
            for token in candidates(headers, None)? {
                if !possible_jwt(&token) {
                    continue;
                }
                let central = central_token(&token);
                match self.verify(&token, central).await {
                    Err(ApiError(StatusCode::UNAUTHORIZED, _)) => continue,
                    Err(err) => return Err(err),
                    Ok(_) if verified.is_some() => {
                        return Err(ApiError(
                            StatusCode::UNAUTHORIZED,
                            "Ambiguous access token cookies",
                        ));
                    }
                    Ok(user) => verified = Some((user, central, token)),
                }
            }
            let (external, central, token) = verified.ok_or_else(unauthorized)?;
            let user = sync_user(db, external, central).await?;
            let id = user["id"]
                .as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(unavailable)?;
            return Ok(Self::selected_session(id, token, &board));
        } else {
            let erp = cookie_values(headers, "access_token");
            if let Some(token) = erp.first() {
                let hash = session_hash(token);
                if let Some(claims) = board.first().and_then(|t| self.local_claims(t).ok())
                    && claims["erpTokenHash"].as_str() == Some(&hash)
                    && let Some(id) = claims["id"]
                        .as_i64()
                        .and_then(|id| i32::try_from(id).ok())
                        .filter(|id| *id > 0)
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM users WHERE id=$1 AND ban IS NOT TRUE)",
                    )
                    .bind(id)
                    .fetch_one(db)
                    .await?
                {
                    return Ok(Session {
                        id,
                        cookie: None,
                        access_token: Some(token.clone()),
                    });
                }
                let user = sync_user(
                    db,
                    self.verify(token, central_token(token)).await?,
                    central_token(token),
                )
                .await?;
                let mut claims = user.clone();
                let now = chrono::Utc::now().timestamp();
                claims["iat"] = json!(now);
                claims["exp"] = json!(now + 86400);
                claims["erpTokenHash"] = json!(hash);
                let key = self.key.as_ref().ok_or_else(unavailable)?;
                let board_token = jsonwebtoken::encode(
                    &Header::default(),
                    &claims,
                    &EncodingKey::from_secret(key.as_bytes()),
                )
                .map_err(|_| unavailable())?;
                (
                    user,
                    Some(format!(
                        "board_token={board_token}; Path=/; Max-Age=86400; HttpOnly; SameSite=Lax"
                    )),
                    token.clone(),
                )
            } else if self.local_dev && board.is_empty() {
                return Ok(Session {
                    id: 1,
                    cookie: None,
                    access_token: None,
                });
            } else {
                return Err(unauthorized());
            }
        };
        Ok(Session {
            id: user["id"]
                .as_i64()
                .and_then(|i| i32::try_from(i).ok())
                .ok_or_else(unavailable)?,
            cookie,
            access_token: Some(access_token),
        })
    }
}

fn external_id(user: &Value) -> ApiResult<String> {
    let raw = &user["id"];
    let value = if let Some(s) = raw
        .as_str()
        .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
    {
        s.to_owned()
    } else if let Some(n) = raw.as_u64() {
        n.to_string()
    } else {
        return Err(unavailable());
    };
    if !value
        .parse::<u64>()
        .ok()
        .is_some_and(|id| (1..=9007199254740991).contains(&id))
    {
        return Err(unavailable());
    }
    Ok(value)
}

pub(crate) async fn sync_user(db: &PgPool, external: Value, central: bool) -> ApiResult<Value> {
    let erp = external_id(&external)?;
    let field = |name: &str| {
        external
            .get(name)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let verified_number = field("tabel").or_else(|| field("serviceNumber"));
    let number = verified_number.unwrap_or(&erp);
    let login = field("login")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("user-{erp}"));
    let initial = field("initial")
        .or_else(|| field("login"))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("User {erp}"));
    let role = field("role")
        .or_else(|| external["role"]["name"].as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or("-");
    // Both identifiers are unique. An exact match therefore cannot hide a second identity.
    let unchanged = sqlx::query(
        "SELECT id,erp_id,login,service_number,initial,role FROM users
         WHERE erp_id=$1 AND service_number=$2 AND login=$3 AND initial=$4
           AND image IS NOT DISTINCT FROM $5 AND role=$6 AND ban=false",
    )
    .bind(&erp)
    .bind(number)
    .bind(&login)
    .bind(&initial)
    .bind(field("image"))
    .bind(role)
    .fetch_optional(db)
    .await?;
    if let Some(row) = unchanged {
        return Ok(user_payload(&row));
    }

    let mut tx = db.begin().await?;
    // Lock both unique identities before looking them up, including first login.
    for lock in [
        format!("board:auth:erp:{erp}"),
        format!("board:auth:tabel:{number}"),
    ] {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(lock)
            .execute(&mut *tx)
            .await?;
    }
    let rows = sqlx::query("SELECT id,erp_id,ban FROM users WHERE erp_id=$1 OR service_number=$2 ORDER BY id FOR UPDATE")
        .bind(&erp).bind(number).fetch_all(&mut *tx).await?;
    if rows.len() > 1 {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Conflicting Board user identities",
        ));
    }
    let row = if let Some(current) = rows.first() {
        let old = current.get::<Option<String>, _>("erp_id");
        if !central
            && old.as_deref() != Some(&erp)
            && (verified_number.is_none()
                || old.is_some()
                || current.get::<Option<bool>, _>("ban") == Some(true))
        {
            return Err(unauthorized());
        }
        let id = current.get::<i32, _>("id");
        sqlx::query(r#"UPDATE users SET erp_id=$1,service_number=$2,login=$3,initial=$4,image=$5,role=$6,ban=false,"updatedAt"=now()
            WHERE id=$7 AND (erp_id,service_number,login,initial,image,role,ban) IS DISTINCT FROM ($1,$2,$3,$4,$5,$6,false)"#)
            .bind(&erp).bind(number).bind(&login).bind(&initial).bind(field("image")).bind(role).bind(id).execute(&mut *tx).await?;
        sqlx::query("SELECT * FROM users WHERE id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
    } else {
        sqlx::query(r#"INSERT INTO users (erp_id,service_number,login,initial,image,role,ban,"createdAt","updatedAt")
            VALUES($1,$2,$3,$4,$5,$6,false,now(),now()) RETURNING *"#)
            .bind(&erp).bind(number).bind(&login).bind(&initial).bind(field("image")).bind(role).fetch_one(&mut *tx).await?
    };
    let payload = user_payload(&row);
    tx.commit().await?;
    Ok(payload)
}
