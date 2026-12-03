use crate::{
    auth::{Auth, Session, encode_cookie_component},
    http::{ApiError, ApiResult, App, Db, User},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Counter {
    entity_id: i32,
    total: i64,
    unread: i64,
}

const UNAVAILABLE: ApiError = ApiError(
    StatusCode::SERVICE_UNAVAILABLE,
    "Не удалось получить счётчики комментариев",
);

pub async fn read(
    app: &App,
    session: &Session,
    headers: &HeaderMap,
    ids: Vec<i32>,
    mark: bool,
    only: bool,
) -> ApiResult<Value> {
    Gateway::configured(&app.auth)
        .read(session, headers, ids, mark, only)
        .await
}

struct Gateway<'a> {
    auth: &'a Auth,
    key: Option<String>,
}

async fn fetch_counters(request: reqwest::RequestBuilder, mark: bool) -> ApiResult<Vec<Counter>> {
    let budget = Duration::from_secs(15);
    let started = std::time::Instant::now();
    // A read can be repeated if the peer closes the connection before sending headers.
    let retry = if mark { None } else { request.try_clone() };
    let response = match request.timeout(budget).send().await {
        Err(error) if error.is_request() && !error.is_connect() && !error.is_timeout() => {
            match (retry, budget.checked_sub(started.elapsed())) {
                (Some(request), Some(remaining)) if !remaining.is_zero() => {
                    eprintln!(
                        "Retrying interrupted comment counter read: {}",
                        error.without_url()
                    );
                    request.timeout(remaining).send().await
                }
                _ => Err(error),
            }
        }
        result => result,
    };
    let response = response
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| {
            eprintln!("Comment counter request failed: {}", error.without_url());
            UNAVAILABLE
        })?;
    response.json().await.map_err(|error| {
        eprintln!("Invalid comment counter response: {}", error.without_url());
        UNAVAILABLE
    })
}

impl<'a> Gateway<'a> {
    fn configured(auth: &'a Auth) -> Self {
        Self {
            auth,
            key: std::env::var("COMMENTS_COUNTERS_KEY").ok(),
        }
    }

    async fn read(
        &self,
        session: &Session,
        headers: &HeaderMap,
        ids: Vec<i32>,
        mark: bool,
        only: bool,
    ) -> ApiResult<Value> {
        let token = session
            .access_token
            .as_deref()
            .ok_or(ApiError(StatusCode::UNAUTHORIZED, "Требуется сессия ERP"))?;
        let api = self
            .auth
            .erp
            .as_deref()
            .ok_or(UNAVAILABLE)?
            .trim_end_matches('/');
        let key = self
            .key
            .as_deref()
            .filter(|s| s.len() >= 32)
            .ok_or(UNAVAILABLE)?;
        let prefix = if api.ends_with("/api") { "" } else { "/api" };
        let mut tasks = vec![];
        let (mut total, mut unread) = (0i64, 0i64);
        for batch in ids.chunks(500) {
            let mut body = json!({"entityType":"tasks","entityIds":batch,"markRead":mark});
            if only {
                body["totalsOnly"] = true.into()
            }
            let mut req = self
                .auth
                .client
                .post(format!("{api}{prefix}/comments/counters"))
                .header("X-Comments-Counters-Key", key)
                .header("compress", "no-compress")
                .json(&body);
            if headers.contains_key(header::AUTHORIZATION) {
                req = req.bearer_auth(token)
            } else {
                let encoded = encode_cookie_component(token);
                req = req.header(header::COOKIE, format!("access_token={encoded}"));
            }
            for name in [header::ORIGIN, header::REFERER] {
                if let Some(v) = headers.get(&name) {
                    req = req.header(name, v)
                }
            }
            let values = fetch_counters(req, mark).await?;
            let mut missing: HashSet<_> = batch.iter().copied().collect();
            for row in values {
                if !missing.remove(&row.entity_id)
                    || row.total > 9007199254740991
                    || !(0..=row.total).contains(&row.unread)
                {
                    return Err(UNAVAILABLE);
                }
                total = total.checked_add(row.total).ok_or(UNAVAILABLE)?;
                unread = unread.checked_add(row.unread).ok_or(UNAVAILABLE)?;
                if row.total > 0 || mark {
                    tasks.push(
                        json!({"taskId":row.entity_id,"total":row.total,"unread":row.unread}),
                    );
                }
            }
            if !missing.is_empty() {
                return Err(UNAVAILABLE);
            }
        }
        Ok(json!({"tasks":tasks,"taskIds":ids,"total":total,"unread":unread}))
    }
}

fn visit(items: &mut [Value], f: &mut impl FnMut(&mut Value)) {
    for item in items {
        f(item);
        if let Some(children) = item.get_mut("subtasks").and_then(Value::as_array_mut) {
            visit(children, f)
        }
    }
}
pub async fn attach(
    app: &App,
    user: &Session,
    headers: &HeaderMap,
    cards: &mut [Value],
) -> ApiResult<()> {
    if !app.enrich_comments {
        return Ok(());
    }
    Gateway::configured(&app.auth)
        .attach(user, headers, cards)
        .await
}

impl Gateway<'_> {
    async fn attach(
        &self,
        user: &Session,
        headers: &HeaderMap,
        cards: &mut [Value],
    ) -> ApiResult<()> {
        if cards.is_empty() {
            return Ok(());
        }
        let mut ids = vec![];
        let mut seen = HashSet::new();
        visit(cards, &mut |item| {
            if let Some(id) = item["id"].as_i64().and_then(|v| i32::try_from(v).ok())
                && seen.insert(id)
            {
                ids.push(id)
            }
        });
        let result = self.read(user, headers, ids, false, true).await?;
        let counts: HashMap<_, _> = result["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| (v["taskId"].as_i64(), v["total"].clone()))
            .collect();
        visit(cards, &mut |item| {
            item["commentsCount"] = counts
                .get(&item["id"].as_i64())
                .cloned()
                .unwrap_or(json!(0))
        });
        Ok(())
    }
}

#[cfg(test)]
mod reference;

pub async fn mark(
    State(app): Db,
    Extension(user): User,
    Path(id): Path<i32>,
    headers: HeaderMap,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let mut db = crate::browse::snapshot(&app).await?;
    crate::tasks::check_access(&mut db, id, user.id).await?;
    db.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(read(&app, &user, &headers, vec![id], true, false).await?),
    ))
}
