//! Direct ports of time-report, standalone-time and executor-planning permission.guard.spec.ts.
use super::*;
use crate::{auth::cookie_values, filters::Filters};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::Query,
    http::{HeaderMap, header},
    middleware,
    routing::get,
};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[derive(Clone, Default)]
struct Erp {
    answer: Arc<Mutex<(StatusCode, Value)>>,
    requests: Arc<Mutex<Vec<HeaderMap>>>,
}

struct Fixture {
    app: Router,
    auth: Auth,
    erp: Erp,
    calls: Arc<Mutex<Vec<Value>>>,
    listener: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.listener.abort()
    }
}

const REPORT: &str = "/tasks/time-report";
const ASSIGNMENTS: &str = "/tasks/by-executor";
const WORKLOAD: &str = "/tasks/executor-workload";
const STANDALONE: &str = "/time-entries";

fn grant(resource: &str, action: &str) -> Value {
    json!({"resource_code":resource,"action":action})
}
fn view_time() -> Value {
    grant("general.time-tracking", "view")
}
fn write_time() -> Value {
    grant("general.time-tracking", "create")
}
fn projects() -> Value {
    grant("general.projects", "view")
}

impl Fixture {
    async fn new() -> Self {
        let erp = Erp::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/", listener.local_addr().unwrap());
        let mock = Router::new()
            .route(
                "/api/authorization/me",
                get(|State(erp): State<Erp>, headers: HeaderMap| async move {
                    erp.requests.lock().unwrap().push(headers);
                    let (status, body) = erp.answer.lock().unwrap().clone();
                    (status, Json(body))
                }),
            )
            .with_state(erp.clone());
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let auth = Auth::with_test_erp(url);
        let calls = Arc::new(Mutex::new(vec![]));
        let app = Router::new()
            .route(REPORT, get(record))
            .route(ASSIGNMENTS, get(record))
            .route(WORKLOAD, get(record))
            .route(STANDALONE, get(record).post(record))
            .route_layer(middleware::from_fn_with_state(
                auth.clone(),
                super::authorize,
            ))
            .with_state(calls.clone());
        Self {
            erp,
            app,
            auth,
            calls,
            listener: server,
        }
    }
    fn reply(&self, status: u16, body: Value) {
        *self.erp.answer.lock().unwrap() = (StatusCode::from_u16(status).unwrap(), body)
    }
    fn grants(&self, list: Vec<Value>) {
        self.reply(200, json!({"permissions":list}))
    }
    fn received(&self) -> Vec<HeaderMap> {
        self.erp.requests.lock().unwrap().clone()
    }
    fn service_calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }
    async fn offline(&self) {
        self.listener.abort();
        while !self.listener.is_finished() {
            tokio::task::yield_now().await
        }
    }
    async fn call(
        &self,
        path: &str,
        cookie: Option<&str>,
        bearer: Option<&str>,
        body: Option<Value>,
        status: u16,
    ) -> Value {
        let mut builder = Request::builder().uri(path).method(if body.is_some() {
            Method::POST
        } else {
            Method::GET
        });
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, c)
        }
        if let Some(b) = bearer {
            builder = builder.header(header::AUTHORIZATION, b)
        }
        let mut req = builder
            .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
            .unwrap();
        // As in the source suites, authentication has already put board user 42 on this request.
        let token = cookie_values(req.headers(), "access_token")
            .into_iter()
            .next();
        req.extensions_mut().insert(Session {
            id: 42,
            cookie: None,
            access_token: token,
        });
        let response = self.app.clone().oneshot(req).await.unwrap();
        let actual = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        assert_eq!(
            actual,
            status,
            "{path}: {}",
            String::from_utf8_lossy(&bytes)
        );
        if bytes.is_empty() {
            return Value::Null;
        }
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        // The original isolated guard suites run without the global HTTP exception filter.
        response.get("message").cloned().unwrap_or(response)
    }
}

async fn record(
    State(calls): State<Arc<Mutex<Vec<Value>>>>,
    Extension(user): Extension<Session>,
    Query(params): Query<Vec<(String, String)>>,
    req: Request,
) -> StatusCode {
    let path = req.uri().path();
    let query: serde_json::Map<_, _> = params.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let entry = if req.method() == Method::POST {
        let Ok(bytes) = to_bytes(req.into_body(), 65536).await else {
            return StatusCode::BAD_REQUEST;
        };
        let Ok(body) = serde_json::from_slice::<crate::time::Entry>(&bytes) else {
            return StatusCode::BAD_REQUEST;
        };
        calls.lock().unwrap().push(json!([null, body, user.id]));
        return StatusCode::CREATED;
    } else if path == ASSIGNMENTS {
        let Ok((filters, id)) = crate::task_views::executor_filters(Filters(params)) else {
            return StatusCode::BAD_REQUEST;
        };
        json!([user.id,{"scope":filters.one("scope").unwrap()},id.map(|n|n.to_string())])
    } else {
        json!([user.id, query])
    };
    calls.lock().unwrap().push(entry);
    StatusCode::OK
}

fn assert_transport(headers: &HeaderMap, cookie: Option<&str>, bearer: Option<&str>) {
    assert_eq!(
        headers.get(header::COOKIE).map(|v| v.to_str().unwrap()),
        cookie
    );
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .map(|v| v.to_str().unwrap()),
        bearer
    );
    assert_eq!(headers["compress"], "no-compress");
}

macro_rules! invalid_matrix {
    ($name:ident,$value:expr) => {
        #[tokio::test]
        async fn $name() {
            let f = Fixture::new().await;
            f.reply(200, $value);
            f.call(READ, Some(COOKIE), None, None, 503).await;
            assert!(f.service_calls().is_empty());
        }
    };
}
macro_rules! erp_rejects {
    ($name:ident,$status:literal,$expected:literal) => {
        #[tokio::test]
        async fn $name() {
            let f = Fixture::new().await;
            f.reply($status, json!({}));
            f.call(REJECT, Some(COOKIE), None, None, $expected).await;
            assert!(f.service_calls().is_empty());
        }
    };
}
macro_rules! transport_failures {
    () => {
        invalid_matrix!(null_matrix,Value::Null);
        invalid_matrix!(missing_matrix,json!({}));
        invalid_matrix!(boolean_matrix,json!({"permissions":true}));
        invalid_matrix!(malformed_grant,json!({"permissions":[{"resource_code":1}]}));
        erp_rejects!(erp_unauthorized,401,401);
        erp_rejects!(erp_forbidden,403,403);
        erp_rejects!(erp_internal_error,500,503);
        #[tokio::test] async fn unreachable(){
            let f=Fixture::new().await;
            f.offline().await;
            f.call(REJECT,Some(COOKIE),None,None,503).await;
            assert!(f.service_calls().is_empty())
        }
    }
}

mod time_report {
    use super::*;
    const READ: &str = REPORT;
    const REJECT: &str = REPORT;
    const COOKIE: &str = "access_token=erp-session";
    transport_failures!();
    #[tokio::test]
    async fn both_grants_and_cookie_only() {
        let f = Fixture::new().await;
        f.grants(vec![view_time(), projects()]);
        f.call(
            REPORT,
            Some("access_token=erp-session; board_token=board-session; other=private"),
            None,
            None,
            200,
        )
        .await;
        assert_eq!(f.service_calls(), [json!([42, {}])]);
        assert_transport(&f.received()[0], Some(COOKIE), None);
    }
    macro_rules! denied {
        ($name:ident,$grants:expr) => {
            #[tokio::test]
            async fn $name() {
                let f = Fixture::new().await;
                f.grants($grants);
                let r = f.call(REPORT, Some(COOKIE), None, None, 403).await;
                assert_eq!(r["code"], "PERMISSION_DENIED");
                assert!(f.service_calls().is_empty())
            }
        };
    }
    denied!(no_permissions, vec![]);
    denied!(only_time, vec![view_time()]);
    denied!(only_projects, vec![projects()]);
    denied!(
        other_resource,
        vec![grant("general.work-results", "view"), projects()]
    );
    denied!(
        wrong_action,
        vec![grant("general.time-tracking", "update"), projects()]
    );
    #[tokio::test]
    async fn revoked() {
        let f = Fixture::new().await;
        f.grants(vec![view_time(), projects()]);
        f.call(REPORT, Some(COOKIE), None, None, 200).await;
        f.calls.lock().unwrap().clear();
        f.grants(vec![projects()]);
        f.call(REPORT, Some(COOKIE), None, None, 403).await;
        assert_eq!(f.received().len(), 2);
        assert!(f.service_calls().is_empty());
    }
    #[tokio::test]
    async fn board_cookie_only() {
        let f = Fixture::new().await;
        f.call(REPORT, Some("board_token=local-session"), None, None, 401)
            .await;
        assert!(f.received().is_empty());
        assert!(f.service_calls().is_empty());
    }
    #[tokio::test]
    async fn raw_bearer_cannot_replace_verified_session() {
        let f = Fixture::new().await;
        f.call(REPORT, None, Some("Bearer delegated-session"), None, 401)
            .await;
        assert!(f.received().is_empty());
        assert!(f.service_calls().is_empty());
    }
    #[tokio::test]
    async fn delegated_report_uses_personal_grants() {
        let f = Fixture::new().await;
        f.grants(vec![view_time(), projects()]);
        let user = Session {
            id: 42,
            cookie: None,
            access_token: Some("delegated-session".into()),
        };
        Policy::TimeReport
            .check(&f.auth, &user, true)
            .await
            .unwrap();
        assert_transport(&f.received()[0], None, Some("Bearer delegated-session"));
        f.grants(vec![projects()]);
        assert_eq!(
            Policy::TimeReport
                .check(&f.auth, &user, true)
                .await
                .unwrap_err()
                .0,
            403
        );
        assert_eq!(f.received().len(), 2);
    }
    #[tokio::test]
    async fn empty_delegation() {
        let f = Fixture::new().await;
        let user = Session {
            id: 42,
            cookie: None,
            access_token: Some(String::new()),
        };
        assert_eq!(
            Policy::TimeReport
                .check(&f.auth, &user, true)
                .await
                .unwrap_err()
                .0,
            401
        );
        assert!(f.received().is_empty());
    }
}

mod planning {
    use super::*;
    const READ: &str = ASSIGNMENTS;
    const REJECT: &str = WORKLOAD;
    const COOKIE: &str = "access_token=verified-session";
    transport_failures!();
    macro_rules! accepted {
        ($name:ident,$resource:literal)=>{#[tokio::test] async fn $name(){
            let f=Fixture::new().await;f.grants(vec![grant($resource,"view")]);
            for path in [ASSIGNMENTS,WORKLOAD]{
                f.call(&format!("{path}?erpUserId=71"),Some("access_token=verified-session; board_token=ignored; other=ignored"),None,None,200).await;
            }
            assert_eq!(f.service_calls(),[json!([42,{"scope":"assigned"},"71"]),json!([42,{"erpUserId":"71"}])]);
            assert_transport(f.received().last().unwrap(),Some(COOKIE),None);
        }};
    }
    accepted!(overview_view, "production.overview");
    accepted!(tasks_view, "production.tasks");
    macro_rules! denied {
        ($name:ident,$grants:expr) => {
            #[tokio::test]
            async fn $name() {
                let f = Fixture::new().await;
                f.grants($grants);
                for path in [ASSIGNMENTS, WORKLOAD] {
                    let r = f.call(path, Some(COOKIE), None, None, 403).await;
                    assert_eq!(r["code"], "PERMISSION_DENIED");
                    assert_eq!(r["requirementMode"], "anyOf");
                }
                assert!(f.service_calls().is_empty())
            }
        };
    }
    denied!(no_permissions, vec![]);
    denied!(only_projects, vec![projects()]);
    denied!(wrong_action, vec![grant("production.tasks", "update")]);
    #[tokio::test]
    async fn board_cookie_only() {
        let f = Fixture::new().await;
        for path in [ASSIGNMENTS, WORKLOAD] {
            f.call(
                &format!("{path}?erpUserId=71"),
                Some("board_token=local-session"),
                None,
                None,
                401,
            )
            .await;
        }
        assert!(f.received().is_empty());
        assert!(f.service_calls().is_empty());
    }
    #[tokio::test]
    async fn revoked() {
        let f = Fixture::new().await;
        f.grants(vec![grant("production.tasks", "view")]);
        f.call(ASSIGNMENTS, Some(COOKIE), None, None, 200).await;
        f.grants(vec![]);
        f.call(ASSIGNMENTS, Some(COOKIE), None, None, 403).await;
        assert_eq!(f.service_calls().len(), 1);
        assert_eq!(f.received().len(), 2);
    }
}

mod standalone {
    use super::*;
    const COOKIE: &str = "access_token=test";
    #[tokio::test]
    async fn view_without_projects() {
        let f = Fixture::new().await;
        f.grants(vec![view_time()]);
        f.call(
            "/time-entries?start=2026-11-01T00:00:00Z&end=2026-12-01T00:00:00Z",
            Some(COOKIE),
            None,
            None,
            200,
        )
        .await;
        assert_eq!(f.service_calls().len(), 1);
    }
    macro_rules! denied {($name:ident,$list:expr)=>{#[tokio::test] async fn $name(){
        let f=Fixture::new().await;f.grants($list);
        f.call(STANDALONE,Some(COOKIE),None,Some(json!({"durationMinutes":30})),403).await;
        assert!(f.service_calls().is_empty());
    }};}
    denied!(no_grants, vec![]);
    denied!(view_only, vec![view_time()]);
    denied!(create_only, vec![write_time()]);
    denied!(unrelated_create, vec![grant("general.projects", "create")]);
    #[tokio::test]
    async fn recorder_from_session() {
        let f = Fixture::new().await;
        f.grants(vec![view_time(), write_time()]);
        f.call(
            STANDALONE,
            Some(COOKIE),
            None,
            Some(json!({"durationMinutes":30,"userId":19,"comment":"Other employee"})),
            201,
        )
        .await;
        assert_eq!(
            f.service_calls(),
            [json!([null,{"userId":19,"durationMinutes":30,"comment":"Other employee"},42])]
        );
        f.call(
            STANDALONE,
            Some(COOKIE),
            None,
            Some(json!({"durationMinutes":30,"createdById":19})),
            400,
        )
        .await;
    }
    #[tokio::test]
    async fn missing_malformed_or_offline() {
        let f = Fixture::new().await;
        let body = Some(json!({"durationMinutes":30}));
        f.call(STANDALONE, None, None, body.clone(), 401).await;
        f.reply(200, json!({}));
        f.call(STANDALONE, Some(COOKIE), None, body, 503).await;
        f.offline().await;
        f.call(STANDALONE, Some(COOKIE), None, None, 503).await;
        assert!(f.service_calls().is_empty());
    }
}
