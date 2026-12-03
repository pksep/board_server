use crate::{
    auth::{Auth, Session},
    http::ApiError,
};
use axum::{
    Extension, Json,
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub enum Policy {
    TimeReport,
    StandaloneRead,
    StandaloneCreate,
    Planning,
}

impl Policy {
    pub fn for_request(method: &Method, path: &str) -> Option<Self> {
        match (method, path.trim_start_matches("/api")) {
            (&Method::GET, "/tasks/time-report") => Some(Self::TimeReport),
            (&Method::GET, "/time-entries") => Some(Self::StandaloneRead),
            (&Method::POST, "/time-entries") => Some(Self::StandaloneCreate),
            (&Method::GET, "/tasks/by-executor" | "/tasks/executor-workload") => {
                Some(Self::Planning)
            }
            _ => None,
        }
    }

    fn requirements(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::TimeReport => &[
                ("general.time-tracking", "view"),
                ("general.projects", "view"),
            ],
            Self::StandaloneRead => &[("general.time-tracking", "view")],
            Self::StandaloneCreate => &[
                ("general.time-tracking", "view"),
                ("general.time-tracking", "create"),
            ],
            Self::Planning => &[
                ("production.overview", "view"),
                ("production.tasks", "view"),
            ],
        }
    }

    pub async fn check(
        self,
        auth: &Auth,
        session: &Session,
        delegated: bool,
    ) -> Result<(), Rejection> {
        let grants =
            auth.permissions(session, delegated)
                .await
                .map_err(|ApiError(status, _)| {
                    let text = match (status, self) {
                        (StatusCode::UNAUTHORIZED, _)
                            if session
                                .access_token
                                .as_deref()
                                .is_some_and(|s| !s.is_empty()) =>
                        {
                            "Сессия ERP истекла"
                        }
                        (StatusCode::UNAUTHORIZED, Self::TimeReport) if delegated => {
                            "Для отчёта нужен действующий MCP token"
                        }
                        (StatusCode::UNAUTHORIZED, Self::TimeReport) => {
                            "Для отчёта нужна действующая сессия ERP"
                        }
                        (StatusCode::UNAUTHORIZED, Self::Planning) => {
                            "Для планирования нужна действующая сессия ERP"
                        }
                        (StatusCode::UNAUTHORIZED, _) => {
                            "Для учёта времени нужна действующая сессия ERP"
                        }
                        (StatusCode::FORBIDDEN, Self::Planning) => {
                            "Нет доступа к планированию производства"
                        }
                        (StatusCode::FORBIDDEN, _) => "Нет доступа к учёту времени",
                        (_, Self::Planning) => {
                            "Не удалось проверить доступ к планированию производства"
                        }
                        _ => "Не удалось проверить доступ к учёту времени",
                    };
                    let label = match status {
                        StatusCode::UNAUTHORIZED => "Unauthorized",
                        StatusCode::FORBIDDEN => "Forbidden",
                        _ => "Service Unavailable",
                    };
                    Rejection(
                        status,
                        json!({"statusCode":status.as_u16(),"error":label,"message":text}),
                    )
                })?;
        let required = self.requirements();
        let mut matches = required.iter().map(|(r, a)| {
            grants
                .iter()
                .any(|(resource, action)| resource == r && action == a)
        });
        let any = matches!(self, Self::Planning);
        if if any {
            matches.any(|b| b)
        } else {
            matches.all(|b| b)
        } {
            return Ok(());
        }
        let message = match self {
            Self::Planning => "Для просмотра загрузки нужно право просмотра производства или ПЗ",
            Self::TimeReport => "Для отчёта нужны права просмотра учёта времени и проектов",
            _ => "Недостаточно прав для записи времени",
        };
        Err(Rejection(
            StatusCode::FORBIDDEN,
            json!({"code":"PERMISSION_DENIED","message":message,
            "requirementMode":if any {"anyOf"} else {"allOf"},
            "requiredPermissions":required.iter().map(|(resource,action)|json!({"resource":resource,"action":action})).collect::<Vec<_>>()}),
        ))
    }
}

#[derive(Debug)]
pub struct Rejection(pub StatusCode, pub Value);

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(json!({"statusCode":self.0.as_u16(),"message":self.1})),
        )
            .into_response()
    }
}

pub async fn authorize(
    State(auth): State<Auth>,
    Extension(session): Extension<Session>,
    req: Request,
    next: Next,
) -> Response {
    let Some(policy) = Policy::for_request(req.method(), req.uri().path()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let delegated = req.extensions().get::<crate::mcp::Delegated>().is_some();
    match policy.check(&auth, &session, delegated).await {
        Ok(()) => next.run(req).await,
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod reference;
