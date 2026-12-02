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

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(json!({"statusCode":self.0.as_u16(),"message":self.1})),
        )
            .into_response()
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
    pub auth: Auth,
    origins: Vec<String>,
    test_origin: bool,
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

async fn authenticated(
    State(app): State<App>,
    mut req: Request,
    next: Next,
) -> ApiResult<Response> {
    let session = app.auth.session(&app.db, req.headers()).await?;
    let cookie = session
        .cookie
        .as_deref()
        .map(HeaderValue::from_str)
        .transpose()
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Invalid session cookie"))?;
    req.extensions_mut().insert(session);
    let mut response = next.run(req).await;
    if let Some(cookie) = cookie {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

async fn allowed_origin(State(app): State<App>, req: Request, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .or_else(|| req.headers().get(header::REFERER))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| reqwest::Url::parse(v).ok())
        .map(|u| u.origin().ascii_serialization());
    if app.test_origin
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

pub async fn serve(db: PgPool) -> anyhow::Result<()> {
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
    let app = App {
        db,
        auth: Auth::from_env()?,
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
            app.clone(),
            crate::time::authorize,
        ));
    let secured = Router::new()
        .merge(reports)
        .route("/api/boards/{id}/tasks", get(tasks::board_tasks))
        .route("/api/tasks/{id}", get(tasks::task))
        .route("/api/tasks/{id}/subtasks", get(tasks::subtasks))
        .route("/api/tasks/{id}/history", get(tasks::history))
        .route(
            "/api/tasks/{id}/time-entries",
            get(tasks::time_entries).post(crate::time::add_task),
        )
        .route("/api/projects", get(browse::projects))
        .route(
            "/api/projects/{id}",
            get(browse::project).delete(browse::delete_project),
        )
        .route("/api/projects/reorder", patch(browse::reorder))
        .route("/api/projects/{id}/favorite", patch(browse::favorite))
        .route("/api/projects/check-prefix/{prefix}", get(browse::prefix))
        .route("/api/projects/{id}/boards", get(browse::boards))
        .route("/api/boards/{id}", get(browse::board))
        .route("/api/boards/{id}/columns", get(browse::columns))
        .route(
            "/api/projects/{id}/tags",
            get(tags::list).post(tags::create),
        )
        .route("/api/tags/{id}", put(tags::update).delete(tags::remove))
        .route_layer(middleware::from_fn_with_state(app.clone(), authenticated));
    let cors = CorsLayer::new()
        .allow_credentials(true)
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
        .route("/api/auth/check", post(check))
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), allowed_origin))
        .layer(cors)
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
    axum::serve(listener, router).await?;
    Ok(())
}

pub type User = Extension<crate::auth::Session>;
pub type Db = State<App>;
