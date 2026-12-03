use crate::{
    auth::{Session, sync_user},
    http::{ApiError, ApiResult, App, Db},
    mcp_tools,
};
use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{collections::HashSet, env, net::SocketAddr, sync::LazyLock, time::Duration};

pub static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("mcp_catalog.json")).expect("built-in MCP catalog")
});
pub const SCOPES: [&str; 5] = [
    "projects:read",
    "projects:create",
    "projects:update",
    "projects:members",
    "projects:delete",
];
#[derive(Clone)]
pub struct Backend(pub Router);

/// Marker carried only by in-process requests authenticated through MCP introspection.
#[derive(Clone, Copy)]
pub struct Delegated;

pub struct Actor {
    pub session: Session,
    pub client: String,
    pub(crate) scopes: HashSet<String>,
}
fn setting(k: &str) -> Option<String> {
    env::var(k).ok().filter(|v| !v.is_empty())
}
fn urls(app: &App, headers: &HeaderMap) -> (String, String, String) {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<axum::http::uri::Authority>().ok())
        .map(|a| a.to_string())
        .unwrap_or_else(|| "localhost".into());
    let resource = setting("MCP_PROJECTS_RESOURCE_URL")
        .unwrap_or_else(|| format!("http://{host}/mcp/projects"))
        .trim_end_matches('/')
        .to_string();
    let issuer = setting("MCP_AUTH_ISSUER")
        .or_else(|| app.auth.erp.clone())
        .unwrap_or_else(|| format!("http://{host}"))
        .trim_end_matches('/')
        .trim_end_matches("/api")
        .to_string();
    let meta = metadata_url(&resource);
    (resource, issuer, meta)
}
fn metadata_url(resource: &str) -> String {
    reqwest::Url::parse(resource.trim_end_matches('/'))
        .ok()
        .map(|u| {
            format!(
                "{}/.well-known/oauth-protected-resource{}",
                u.origin().ascii_serialization(),
                u.path()
            )
        })
        .unwrap_or_default()
}
pub async fn metadata(State(app): Db, headers: HeaderMap) -> Json<Value> {
    let (r, i, _) = urls(&app, &headers);
    Json(
        json!({"resource":r,"authorization_servers":[i],"scopes_supported":SCOPES,"bearer_methods_supported":["header"]}),
    )
}
const AUTH: ApiError = ApiError(StatusCode::UNAUTHORIZED, "Требуется действующий токен MCP");
async fn actor(app: &App, h: &HeaderMap, peer: SocketAddr) -> ApiResult<Actor> {
    let development = Development::from_env();
    actor_with(app, h, peer, development.as_ref()).await
}
struct Development {
    key: String,
    user: Option<i32>,
    scopes: HashSet<String>,
}
impl Development {
    fn from_env() -> Option<Self> {
        if env::var("MCP_PROJECTS_LOCAL_DEV_ENABLED").as_deref() != Ok("true")
            || env::var("APPLICATION_TYPE").as_deref() != Ok("development")
            || !matches!(
                env::var("HOST").as_deref(),
                Ok("localhost" | "127.0.0.1" | "::1")
            )
        {
            return None;
        }
        Some(Self {
            key: setting("MCP_PROJECTS_LOCAL_API_KEY")?,
            user: setting("MCP_PROJECTS_LOCAL_USER_ID").and_then(|s| s.parse().ok()),
            scopes: setting("MCP_PROJECTS_LOCAL_SCOPES")
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        })
    }
}
async fn actor_with(
    app: &App,
    h: &HeaderMap,
    peer: SocketAddr,
    development: Option<&Development>,
) -> ApiResult<Actor> {
    let values = h.get_all(header::AUTHORIZATION);
    if values.iter().count() != 1 {
        return Err(AUTH);
    }
    let raw = values
        .iter()
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or(AUTH)?;
    let (kind, token) = raw.split_once(' ').ok_or(AUTH)?;
    if !kind.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || token.len() > 16384
        || token.chars().any(char::is_whitespace)
    {
        return Err(AUTH);
    }
    use subtle::ConstantTimeEq;
    let local = development.filter(|cfg| {
        peer.ip().is_loopback()
            && cfg.key.len() >= 32
            && bool::from(cfg.key.as_bytes().ct_eq(token.as_bytes()))
    });
    let (id, client, scopes) = if let Some(config) = local {
        let id = config.user.ok_or(AUTH)?;
        let ok: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM users WHERE id=$1 AND ban=false)")
                .bind(id)
                .fetch_one(&app.db)
                .await?;
        if !ok {
            return Err(AUTH);
        }
        let scopes = config.scopes.clone();
        if !scopes.contains(SCOPES[0]) {
            return Err(AUTH);
        }
        (
            id,
            h.get("x-mcp-client-id")
                .and_then(|s| s.to_str().ok())
                .unwrap_or("local-development")
                .to_string(),
            scopes,
        )
    } else {
        let url = setting("MCP_PROJECTS_INTROSPECTION_URL")
            .or_else(|| {
                app.auth
                    .erp
                    .as_ref()
                    .map(|s| format!("{}/auth/check", api_base(s)))
            })
            .ok_or(AUTH)?;
        let data: Value = app
            .auth
            .client
            .post(url)
            .json(&json!({"token":token}))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| AUTH)?
            .error_for_status()
            .map_err(|_| AUTH)?
            .json()
            .await
            .map_err(|_| AUTH)?;
        let aud = setting("MCP_PROJECTS_AUDIENCE").unwrap_or_else(|| "board-projects-mcp".into());
        let t = &data["token"];
        let scopes: HashSet<_> = t["scopes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if data["ok"] != true
            || !data["user"].is_object()
            || data["user"]["ban"] == true
            || !(t["audience"] == aud
                || t["audience"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == &aud)))
            || !SCOPES.iter().any(|s| scopes.contains(*s))
        {
            return Err(AUTH);
        }
        let user = sync_user(&app.db, data["user"].clone(), false).await?;
        (
            crate::task_fields::id(&user["id"])?,
            t["clientId"]
                .as_str()
                .unwrap_or("unknown-mcp-client")
                .into(),
            scopes,
        )
    };
    if client.is_empty() || client.len() > 128 {
        return Err(AUTH);
    }
    Ok(Actor {
        session: Session {
            id,
            cookie: None,
            access_token: Some(token.into()),
        },
        client,
        scopes,
    })
}
pub fn api_base(url: &str) -> String {
    let s = url.trim_end_matches('/');
    if s.ends_with("/api") {
        s.into()
    } else {
        format!("{s}/api")
    }
}
fn scope(tool: &str) -> &'static str {
    if tool == "projects_create" {
        SCOPES[1]
    } else if tool == "project_members_update" {
        SCOPES[3]
    } else if tool.ends_with("_delete") {
        SCOPES[4]
    } else if tool.ends_with("_list") || tool.ends_with("_get") {
        SCOPES[0]
    } else {
        SCOPES[2]
    }
}
fn authentication_challenge(e: ApiError, meta: &str) -> Response {
    challenge(e.0, format!("Bearer resource_metadata=\"{meta}\""), e.1)
}
fn challenge(status: StatusCode, h: String, message: &str) -> Response {
    (
        status,
        [(header::WWW_AUTHENTICATE, h)],
        Json(json!({"statusCode":status.as_u16(),"message":message})),
    )
        .into_response()
}
fn rpc_error(id: &Value, code: i32, msg: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})
}
fn protocol(version: Option<&str>) -> &str {
    match version {
        Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) => v,
        _ => "2025-11-25",
    }
}
pub async fn handle(
    State(app): Db,
    Extension(backend): Extension<Backend>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let h = req.headers();
    let (_, _, meta) = urls(&app, h);
    let actor = match actor(&app, h, peer).await {
        Ok(u) => u,
        Err(e) => return authentication_challenge(e, &meta),
    };
    if req.method() != Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response();
    }
    let accept = h
        .get(header::ACCEPT)
        .and_then(|s| s.to_str().ok())
        .unwrap_or("");
    if !(accept.contains("application/json") && accept.contains("text/event-stream")) {
        return (
            StatusCode::NOT_ACCEPTABLE,
            Json(rpc_error(
                &Value::Null,
                -32000,
                "Client must accept application/json and text/event-stream",
            )),
        )
            .into_response();
    }
    if !h
        .get(header::CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .is_some_and(|s| s.split(';').next() == Some("application/json"))
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    if h.get("mcp-protocol-version")
        .is_some_and(|v| v.to_str().ok().is_none_or(|s| protocol(Some(s)) != s))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let body = match to_bytes(req.into_body(), 2 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(rpc_error(&Value::Null, -32700, "Parse error")),
            )
                .into_response();
        }
    };
    dispatch(&app, &backend, &actor, &v).await
}

async fn dispatch(app: &App, backend: &Backend, actor: &Actor, v: &Value) -> Response {
    let id = &v["id"];
    let method = v["method"].as_str().unwrap_or("");
    if v["jsonrpc"] != "2.0"
        || (!id.is_null() && !id.is_string() && !id.is_i64())
        || method.is_empty()
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(rpc_error(id, -32600, "Invalid Request")),
        )
            .into_response();
    }
    if id.is_null() && method.starts_with("notifications/") {
        return StatusCode::ACCEPTED.into_response();
    }
    let p = &v["params"];
    let name = p["name"].as_str().unwrap_or("");
    let required = match method {
        "tools/call" => Some(scope(name)),
        "resources/read" | "resources/list" | "resources/templates/list" => Some(SCOPES[0]),
        _ => None,
    };
    if let Some(s) = required
        && !actor.scopes.contains(s)
    {
        return challenge(
            StatusCode::FORBIDDEN,
            format!("Bearer error=\"insufficient_scope\", scope=\"{s}\""),
            "Недостаточно прав MCP",
        );
    }
    if method == "tools/call"
        && name == "projects_create"
        && p["arguments"]["membersIds"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        && !actor.scopes.contains(SCOPES[3])
    {
        return challenge(
            StatusCode::FORBIDDEN,
            format!(
                "Bearer error=\"insufficient_scope\", scope=\"{}\"",
                SCOPES[3]
            ),
            "Нет права на изменение состава проекта",
        );
    }
    let ctx = mcp_tools::Tools {
        app,
        backend,
        actor,
    };
    let out = match method {
        "initialize" => Ok(
            json!({"protocolVersion":protocol(p["protocolVersion"].as_str()),"capabilities":{"resources":{"listChanged":true},"tools":{"listChanged":true}},
            "serverInfo":{"name":"sep-board-projects","version":"1.0.0"}}),
        ),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools":CATALOG["tools"]})),
        "resources/list" => Ok(json!({"resources":CATALOG["resources"]})),
        "resources/templates/list" => Ok(json!({"resourceTemplates":CATALOG["resourceTemplates"]})),
        "resources/read" => {
            let uri = p["uri"].as_str().unwrap_or("");
            match ctx.resource(uri).await {
                Ok(data) => Ok(
                    json!({"contents":[{"uri":uri,"mimeType":"application/json","text":data.to_string()}]}),
                ),
                Err(e) => Err(rpc_error(id, -32002, e.1)),
            }
        }
        "tools/call" => match CATALOG["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
        {
            None => Err(rpc_error(id, -32602, "Unknown tool")),
            Some(tool) => {
                let input = p.get("arguments").cloned().unwrap_or(json!({}));
                match ctx.call(name, &tool["inputSchema"], input).await {
                    Ok(data) => Ok(
                        json!({"content":[{"type":"text","text":data.to_string()}],"structuredContent":{"data":data}}),
                    ),
                    Err(e) => Ok(json!({"isError":true,"content":[{"type":"text","text":e.1}]})),
                }
            }
        },
        _ => Err(rpc_error(id, -32601, "Method not found")),
    };
    let response = match out {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(e) => e,
    };
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        format!("event: message\ndata: {response}\n\n"),
    )
        .into_response()
}

#[cfg(test)]
mod reference;
