use crate::{auth::Auth, browse, tags, tasks};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{env, net::IpAddr};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};

pub type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub &'static str);

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        crate::operations::Failure::http(self.0, json!(self.1)).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        eprintln!("Database operation failed: {err}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    }
}

#[derive(Clone)]
pub struct App {
    pub db: PgPool,
    pub enrich_comments: bool,
    pub store: Option<crate::storage::Store>,
    pub auth: Auth,
    pub rpc: crate::rpc::Rpc,
    pub realtime: crate::realtime::Realtime,
    pub directory_refresh: std::sync::Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
    origins: Vec<String>,
    test_origin: bool,
}

#[cfg(test)]
impl App {
    pub(crate) async fn isolated(db: &PgPool, auth: Auth) -> anyhow::Result<Self> {
        let url = std::env::var("BOARD_RUST_TEST_RABBITMQ_URL")?;
        let target = reqwest::Url::parse(&url)?;
        anyhow::ensure!(
            matches!(target.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                && target.path().starts_with("/board_rust_test"),
            "isolated test vhost required"
        );
        let connection =
            lapin::Connection::connect(&url, lapin::ConnectionProperties::default()).await?;
        let (_, realtime) =
            crate::realtime::Realtime::new(db.clone(), auth.clone(), "/socket.io".into());
        Ok(Self {
            db: db.clone(),
            enrich_comments: false,
            store: None,
            auth,
            rpc: crate::rpc::Rpc(
                tokio::sync::watch::channel(Some(std::sync::Arc::new(connection))).1,
            ),
            realtime,
            directory_refresh: Default::default(),
            origins: vec![],
            test_origin: false,
        })
    }
}

#[derive(Deserialize)]
struct Check {
    token: Option<String>,
}

async fn check(
    State(app): State<App>,
    Json(body): Json<Check>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    Ok((
        StatusCode::CREATED,
        Json(
            app.auth
                .check(&app.db, body.token.as_deref().unwrap_or(""))
                .await?,
        ),
    ))
}

fn request_url<'a>(original: Option<&'a str>, current: Option<&'a str>) -> Option<&'a str> {
    original.or(current)
}

fn legacy_stream(central: bool, original: Option<&str>, current: Option<&str>) -> bool {
    !central
        && request_url(original, current) == Some("/api/sse-events")
        && current == Some("/api/sse-events")
}
pub(crate) async fn authenticated(
    State(app): State<App>,
    req: Request,
    next: Next,
) -> ApiResult<Response> {
    let original = req
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map(|u| u.0.path());
    if legacy_stream(app.auth.central_enabled(), original, Some(req.uri().path())) {
        return Ok(next.run(req).await);
    }
    let start = std::time::Instant::now();
    let session = app.auth.session(&app.db, req.headers()).await;
    with_session(req, next, session, start).await
}

pub(crate) async fn with_session(
    mut req: Request,
    next: Next,
    session: ApiResult<crate::auth::Session>,
    start: std::time::Instant,
) -> ApiResult<Response> {
    let elapsed = crate::operations::AuthTime(start.elapsed().as_secs_f64() * 1000.);
    let session = match session {
        Ok(session) => session,
        Err(error) => {
            let mut response = error.into_response();
            response.extensions_mut().insert(elapsed);
            return Ok(response);
        }
    };
    let cookie = session
        .cookie
        .as_deref()
        .map(HeaderValue::from_str)
        .transpose()
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Invalid session cookie"))?;
    req.extensions_mut().insert(session);
    let mut response = next.run(req).await;
    response.extensions_mut().insert(elapsed);
    if let Some(cookie) = cookie {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

#[cfg(test)]
mod guard_reference;

async fn allowed_origin(State(app): State<App>, req: Request, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .or_else(|| req.headers().get(header::REFERER))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| reqwest::Url::parse(v).ok())
        .map(|u| u.origin().ascii_serialization());
    if (matches!(
        req.uri().path(),
        "/mcp/projects" | "/.well-known/oauth-protected-resource/mcp/projects"
    ) && !req.headers().contains_key(header::ORIGIN))
        || app.test_origin
        || app
            .origins
            .iter()
            .any(|o| o == "*" || Some(o) == origin.as_ref())
    {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, Json(json!({"message":"Forbidden"}))).into_response()
    }
}

pub async fn serve(
    db: PgPool,
    auth: Auth,
    socket: socketioxide::layer::SocketIoLayer,
    realtime: crate::realtime::Realtime,
    rpc: crate::rpc::Rpc,
) -> anyhow::Result<()> {
    let origins: Vec<String> = ["ALLOWED_ORIGIN", "ERP_CLIENT_OFFLINE_HOST"]
        .iter()
        .filter_map(|k| env::var(k).ok())
        .flat_map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter_map(|s| {
            if s == "*" {
                return Some(s);
            }
            let url = if s.contains("://") {
                s
            } else {
                format!("http://{s}")
            };
            reqwest::Url::parse(&url)
                .ok()
                .map(|u| u.origin().ascii_serialization())
        })
        .collect();
    let store = crate::storage::Store::from_env().await?;
    if let Some(storage) = store.clone() {
        tokio::spawn(storage.cleanup(db.clone()));
    }
    let shutdown_socket = realtime.clone();
    let app = App {
        store,
        enrich_comments: true,
        db,
        auth,
        realtime,
        directory_refresh: Default::default(),
        rpc,
        origins: origins.clone(),
        test_origin: env::var("APPLICATION_TYPE").as_deref() == Ok("test"),
    };
    let reports = Router::new()
        .route(
            "/api/time-entries",
            get(crate::time::standalone_report).post(crate::time::standalone),
        )
        .route("/api/tasks/time-report", get(crate::time::task_report))
        .route_layer(middleware::from_fn_with_state(
            app.auth.clone(),
            crate::permissions::authorize,
        ));
    let planning = Router::new()
        .route("/api/tasks/by-executor", get(crate::task_views::executor))
        .route(
            "/api/tasks/executor-workload",
            get(crate::task_views::workload),
        )
        .route_layer(middleware::from_fn_with_state(
            app.auth.clone(),
            crate::permissions::authorize,
        ));
    let operations = Router::new()
        .merge(planning)
        .route("/api/s3/upload", post(crate::storage::upload))
        .route("/api/s3/presign", post(crate::storage::presign))
        .route(
            "/api/tasks/{id}/attachments/presign",
            post(crate::storage::attachment_link),
        )
        .route(
            "/api/tasks/{id}/attachments/confirm",
            post(crate::storage::confirm),
        )
        .route(
            "/api/tasks/{id}/attachments/{attachment}",
            axum::routing::delete(crate::storage::remove),
        )
        .route("/api/projects/{id}/gantt", get(crate::task_views::gantt))
        .route("/api/tasks/personal", get(crate::task_views::personal))
        .route(
            "/api/columns/{id}/tasks",
            get(crate::task_views::column).post(crate::task_write::create),
        )
        .route(
            "/api/tasks/personal/comment-counters",
            get(crate::task_views::counts),
        )
        .route("/api/tasks/{id}/comments/read", post(crate::comments::mark))
        .merge(reports)
        .route("/api/activity/task-feed", get(crate::activity::feed))
        .route(
            "/api/activity/task-feed/counts",
            get(crate::activity::counts),
        )
        .route("/api/activity/task-feed/read", patch(crate::activity::mark))
        .route("/api/users", post(crate::users::create))
        .route("/api/users/update", post(crate::users::update))
        .route("/api/users/ban", post(crate::users::ban))
        .route("/api/users/tabel/unique", post(crate::users::unique))
        .route("/api/users/pagination/all", post(crate::users::pagination))
        .route("/api/users/list", get(crate::users::list))
        .route("/api/users/{id}", get(crate::users::get))
        .route("/api/boards/{id}/tasks", get(tasks::board_tasks))
        .route(
            "/api/tasks/{id}",
            get(tasks::task)
                .put(crate::task_write::update)
                .delete(crate::task_move::delete),
        )
        .route("/api/tasks/{id}/move", patch(crate::task_move::relocate))
        .route("/api/tasks/{id}/restore", post(crate::task_move::restore))
        .route(
            "/api/tasks/{id}/subtasks",
            get(tasks::subtasks).post(crate::task_write::subtask),
        )
        .route("/api/tasks/{id}/history", get(tasks::history))
        .route(
            "/api/tasks/{id}/time-entries",
            get(tasks::time_entries).post(crate::time::add_task),
        )
        .route(
            "/api/projects",
            get(browse::projects).post(crate::projects::create),
        )
        .route(
            "/api/projects/{id}",
            get(browse::project)
                .put(crate::projects::update)
                .delete(browse::delete_project),
        )
        .route("/api/projects/reorder", patch(browse::reorder))
        .route("/api/projects/{id}/favorite", patch(browse::favorite))
        .route("/api/projects/check-prefix/{prefix}", get(browse::prefix))
        .route(
            "/api/projects/{id}/boards",
            get(browse::boards).post(crate::boards::create),
        )
        .route(
            "/api/projects/{id}/archived-task-columns",
            get(browse::archived_task_columns),
        )
        .route(
            "/api/projects/{id}/boards/reorder",
            patch(crate::boards::reorder),
        )
        .route(
            "/api/boards/{id}",
            get(browse::board)
                .put(crate::boards::update)
                .delete(crate::boards::delete),
        )
        .route("/api/boards/{id}/restore", post(crate::boards::restore))
        .route(
            "/api/boards/{id}/columns",
            get(browse::columns).post(crate::columns::create),
        )
        .route(
            "/api/boards/{id}/columns/reorder",
            patch(crate::columns::reorder),
        )
        .route(
            "/api/columns/{id}",
            put(crate::columns::update).delete(crate::columns::delete),
        )
        .route(
            "/api/projects/{id}/tags",
            get(tags::list).post(tags::create),
        )
        .route("/api/tags/{id}", put(tags::update).delete(tags::remove));
    let mut delegated = app.clone();
    delegated.enrich_comments = false;
    let backend = crate::mcp::Backend(operations.clone().with_state(delegated));
    let secured =
        operations.route_layer(middleware::from_fn_with_state(app.clone(), authenticated));
    let cors = CorsLayer::new()
        .allow_credentials(true)
        .expose_headers([
            header::CONTENT_ENCODING,
            header::WWW_AUTHENTICATE,
            axum::http::HeaderName::from_static("x-request-id"),
            axum::http::HeaderName::from_static("server-timing"),
        ])
        .allow_methods(AllowMethods::mirror_request())
        .allow_headers(AllowHeaders::mirror_request())
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            origin.to_str().ok().is_some_and(|s| {
                origins.iter().any(|o| o == "*" || o == s)
                    || s.strip_prefix("http://localhost:")
                        .is_some_and(|p| p.parse::<u16>().is_ok())
            })
        }));
    let router = secured
        .merge(crate::operations::routes())
        .route("/api/auth/check", post(check))
        .route(
            "/mcp/projects",
            axum::routing::any(crate::mcp::handle).layer(Extension(backend)),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp/projects",
            get(crate::mcp::metadata),
        )
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
        .layer(socket)
        .layer(middleware::from_fn_with_state(app.clone(), allowed_origin))
        .layer(cors)
        .layer(middleware::from_fn(crate::operations::trace))
        .with_state(app);
    let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let port = env::var("PORT")
        .unwrap_or_else(|_| "5000".into())
        .parse::<u16>()?;
    let bind = if host == "localhost" {
        IpAddr::from([127, 0, 0, 1]).to_string()
    } else {
        host
    };
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port)).await?;
    eprintln!("HTTP listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        crate::shutdown_signal().await;
        shutdown_socket.close().await;
    })
    .await?;
    Ok(())
}

pub type User = Extension<crate::auth::Session>;
pub type Db = State<App>;
