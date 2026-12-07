use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(super) struct Call {
    pub path: String,
    pub headers: HeaderMap,
    pub body: Value,
}

pub(super) enum Reply {
    Json(u16, Value),
    Offline,
}

type Handler = Arc<dyn Fn(&Call) -> Option<Reply> + Send + Sync>;
#[derive(Default, Clone)]
pub(super) struct Upstream {
    calls: Arc<Mutex<Vec<Call>>>,
    handler: Arc<Mutex<Option<Handler>>>,
}

impl Upstream {
    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    pub fn respond(&self, f: impl Fn(&Call) -> Option<Reply> + Send + Sync + 'static) {
        *self.handler.lock().unwrap() = Some(Arc::new(f))
    }
    pub fn router(&self) -> Router {
        Router::new().fallback(handle).with_state(self.clone())
    }
}

async fn handle(State(service): State<Upstream>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, 512 * 1024).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    let call = Call {
        path: parts.uri.path().into(),
        headers: parts.headers,
        body,
    };
    service.calls.lock().unwrap().push(call.clone());
    let reply = service
        .handler
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|f| f(&call));
    match reply{
        Some(Reply::Json(status,body))=>(StatusCode::from_u16(status).unwrap(),Json(body)).into_response(),
        Some(Reply::Offline)=>{
            let stream=futures_util::stream::once(async{Err::<String,_>(std::io::Error::other("offline"))});
            Response::new(Body::from_stream(stream))
        }
        None=>match call.path.as_str(){
            "/api/auth/check"=>auth_check(Json(call.body)).await.into_response(),
            "/api/authorization/me"=>Json(json!({"permissions":[{"resource_code":"production.tasks","action":"view"},
                {"resource_code":"general.projects","action":"view"},{"resource_code":"general.time-tracking","action":"view"},
                {"resource_code":"general.time-tracking","action":"create"}]})).into_response(),
            "/api/comments/counters"=>Json(call.body["entityIds"].as_array().unwrap().iter()
                .map(|id|json!({"entityId":id,"total":0,"unread":0})).collect::<Vec<_>>()).into_response(),
            _=>StatusCode::NOT_FOUND.into_response(),
        }
    }
}
