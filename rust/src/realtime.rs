use crate::auth::{Auth, Session};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use socketioxide::{
    SocketIo,
    extract::{Data, SocketRef},
    layer::SocketIoLayer,
};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
#[cfg(test)]
mod gateway_reference;
mod redis_bus;
#[cfg(test)]
mod redis_reference;
#[cfg(test)]
pub(crate) mod socket_fixture;
use redis_bus::{Broadcast, RedisBus};

#[derive(Clone)]
pub struct Realtime {
    io: SocketIo,
    bus: Option<Arc<RedisBus>>,
    db: PgPool,
    auth: Arc<dyn SocketAuth>,
    stop: tokio::sync::watch::Sender<bool>,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum Room {
    Board(i32),
    Project(i32),
}

impl Room {
    fn name(self) -> String {
        match self {
            Self::Board(id) => format!("board:{id}"),
            Self::Project(id) => format!("project:{id}"),
        }
    }
    async fn can_read(self, user: i32, db: &PgPool) -> Result<bool, sqlx::Error> {
        let (id, board) = match self {
            Self::Board(id) => (id, true),
            Self::Project(id) => (id, false),
        };
        sqlx::query_scalar(r#"SELECT EXISTS(SELECT FROM projects p WHERE p."deletedAt" IS NULL AND
            (p.created_by_id=$2 OR EXISTS(SELECT FROM project_members m WHERE m.project_id=p.id AND m.user_id=$2))
            AND p.id=CASE WHEN $3 THEN (SELECT b.project_id FROM boards b WHERE b.id=$1) ELSE $1 END)"#)
            .bind(id).bind(user).bind(board).fetch_one(db).await
    }
}

#[async_trait::async_trait]
trait SocketAuth: Send + Sync {
    fn central_enabled(&self) -> bool;
    async fn connect(
        &self,
        db: &PgPool,
        h: &axum::http::HeaderMap,
    ) -> crate::http::ApiResult<Session>;
    async fn revalidate(
        &self,
        db: &PgPool,
        s: &Session,
        h: &axum::http::HeaderMap,
    ) -> crate::http::ApiResult<i32>;
}
#[async_trait::async_trait]
impl SocketAuth for Auth {
    fn central_enabled(&self) -> bool {
        Auth::central_enabled(self)
    }
    async fn connect(
        &self,
        db: &PgPool,
        h: &axum::http::HeaderMap,
    ) -> crate::http::ApiResult<Session> {
        self.socket_session(db, h).await
    }
    async fn revalidate(
        &self,
        db: &PgPool,
        s: &Session,
        h: &axum::http::HeaderMap,
    ) -> crate::http::ApiResult<i32> {
        self.revalidate_socket(db, s, h).await
    }
}
async fn valid(socket: &SocketRef, db: &PgPool, auth: &dyn SocketAuth) -> bool {
    let Some(session) = socket.extensions.get::<Session>() else {
        return false;
    };
    match auth
        .revalidate(db, &session, &socket.req_parts().headers)
        .await
    {
        Ok(current) if current == session.id => true,
        Err(e) if e.0.is_server_error() => false,
        _ => {
            let _ = socket.emit("auth:revoked", &[(); 0]);
            let _ = socket.clone().disconnect();
            false
        }
    }
}

async fn connect_socket(socket: SocketRef, db: PgPool, auth: Arc<dyn SocketAuth>) {
    for (request, reply, is_board, join) in [
        ("board:join", "board:joined", true, true),
        ("board:leave", "board:left", true, false),
        ("project:join", "project:joined", false, true),
        ("project:leave", "project:left", false, false),
    ] {
        let db = db.clone();
        let auth = auth.clone();
        socket.on(
            request,
            move |socket: SocketRef, Data(body): Data<Value>| {
                let db = db.clone();
                let auth = auth.clone();
                async move {
                    let Some(session) = socket.extensions.get::<Session>() else {
                        let _ = socket.emit("error", &json!({"message":"Не авторизован"}));
                        return;
                    };
                    let field = if is_board { "boardId" } else { "projectId" };
                    let Some(id) = body[field]
                        .as_i64()
                        .and_then(|id| i32::try_from(id).ok())
                        .filter(|id| *id > 0)
                    else {
                        let message = format!("{field} is required and must be a number");
                        let _ = socket.emit("error", &json!({"message":message}));
                        return;
                    };
                    let room = if is_board {
                        Room::Board(id)
                    } else {
                        Room::Project(id)
                    };
                    if join {
                        if !valid(&socket, &db, auth.as_ref()).await {
                            return;
                        }
                        if !room.can_read(session.id, &db).await.unwrap_or(false) {
                            let message = if is_board {
                                "Доска не найдена"
                            } else {
                                "Проект не найден"
                            };
                            let _ = socket.emit("error", &json!({"message":message}));
                            return;
                        }
                        socket.join(room.name());
                    } else {
                        socket.leave(room.name());
                    }
                    let _ = socket.emit(reply, &json!({(field):id}));
                }
            },
        );
    }

    let Ok(session) = auth.connect(&db, &socket.req_parts().headers).await else {
        let _ = socket.disconnect();
        return;
    };
    socket.join(format!("user:{}", session.id));
    socket.extensions.insert(session);
    let _ = socket.emit("activity:ready", &[(); 0]);
}

impl Realtime {
    pub async fn close(&self) {
        self.stop.send_replace(true);
        if let Some(bus) = &self.bus {
            bus.close().await;
        }
        self.io.close().await;
    }

    pub fn new(db: PgPool, auth: Auth, path: String) -> (SocketIoLayer, Self) {
        Self::with_auth(db, Arc::new(auth), path)
    }
    fn with_auth(db: PgPool, auth: Arc<dyn SocketAuth>, path: String) -> (SocketIoLayer, Self) {
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let (layer, io) = SocketIo::builder().req_path(path).build_layer();
        let service = Self {
            io: io.clone(),
            bus: None,
            stop,
            auth: auth.clone(),
            db: db.clone(),
        };
        io.ns("/board", move |socket: SocketRef| {
            connect_socket(socket, db.clone(), auth.clone())
        });
        if service.auth.central_enabled() {
            let watcher = service.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _=stopped.changed()=>break,
                        _=tokio::time::sleep(Duration::from_secs(10))=>watcher.revalidate_connections().await,
                    }
                }
            });
        }
        (layer, service)
    }

    async fn revalidate_connections(&self) {
        if let Some(ns) = self.io.of("/board") {
            stream::iter(ns.sockets())
                .for_each_concurrent(8, |s| async move {
                    valid(&s, &self.db, self.auth.as_ref()).await;
                })
                .await;
        }
    }
    pub async fn connect_redis(&mut self, url: &str, key: String) -> anyhow::Result<()> {
        self.bus = Some(Arc::new(RedisBus::connect(url, key, self.clone()).await?));
        Ok(())
    }

    pub async fn board(&self, id: i32, event: &'static str, data: &Value) {
        self.emit(Room::Board(id), event, data).await;
    }
    pub async fn relocated(&self, source: i32, destination: i32, tasks: &[i32], payload: &Value) {
        if let Some(bus) = &self.bus {
            bus.publish(Broadcast::Relocated {
                source,
                destination,
                tasks: tasks.into(),
                payload: payload.clone(),
            })
            .await;
        }
        self.local_relocated(source, destination, tasks, payload)
            .await;
    }
    async fn local_relocated(&self, source: i32, destination: i32, tasks: &[i32], payload: &Value) {
        let Some(ns) = self.io.of("/board") else {
            return;
        };
        let source = Room::Board(source);
        let destination = Room::Board(destination);
        let sockets = ns.within(vec![source.name(), destination.name()]).sockets();
        stream::iter(sockets)
            .for_each_concurrent(8, |socket| async move {
                let Some(session) = socket.extensions.get::<Session>() else {
                    return;
                };
                if !valid(&socket, &self.db, self.auth.as_ref()).await {
                    return;
                }
                let rooms = socket.rooms();
                let from = rooms.iter().any(|r| r.as_ref() == source.name());
                let to = rooms.iter().any(|r| r.as_ref() == destination.name());
                let can_read_source =
                    from && source.can_read(session.id, &self.db).await.unwrap_or(false);
                let can_read_destination = destination
                    .can_read(session.id, &self.db)
                    .await
                    .unwrap_or(false);
                if can_read_destination && (to || can_read_source) {
                    let _ = socket.emit("task:relocated", payload);
                } else if can_read_source {
                    for id in tasks {
                        let _ = socket.emit("task:deleted", &json!({"id":id}));
                    }
                }
            })
            .await;
    }

    pub async fn availability(&self, id: i32, ban: bool) {
        self.notify(None, "user:availability", &json!({"id":id,"ban":ban}))
            .await;
    }
    pub async fn activity(&self, users: &[i32], read_only: bool, event: impl Into<Option<i32>>) {
        let payload = if read_only {
            json!({"readOnly":true})
        } else {
            event
                .into()
                .map(|id| json!({"eventId":id}))
                .unwrap_or(Value::Null)
        };
        if !users.is_empty() {
            self.notify(Some(users), "activity:changed", &payload).await;
        }
        if !read_only {
            self.notify(None, "activity:general-changed", &payload)
                .await;
        }
    }
    async fn notify(&self, users: Option<&[i32]>, event: &str, payload: &Value) {
        if let Some(bus) = &self.bus {
            bus.publish(Broadcast::Notify {
                users: users.map(<[i32]>::to_vec),
                event: event.into(),
                payload: payload.clone(),
            })
            .await;
        }
        self.local_notify(users, event, payload).await;
    }
    async fn local_notify(&self, users: Option<&[i32]>, event: &str, payload: &Value) {
        if let Some(ns) = self.io.of("/board") {
            stream::iter(ns.sockets())
                .for_each_concurrent(8, |s| async move {
                    if users.is_none_or(|ids| {
                        s.extensions
                            .get::<Session>()
                            .is_some_and(|u| ids.contains(&u.id))
                    }) && valid(&s, &self.db, self.auth.as_ref()).await
                    {
                        if payload.is_null() {
                            let _ = s.emit(event, &[(); 0]);
                        } else {
                            let _ = s.emit(event, payload);
                        }
                    }
                })
                .await;
        }
    }
    pub async fn project(&self, id: i32, event: &'static str, data: &Value) {
        self.emit(Room::Project(id), event, data).await;
    }
    async fn emit(&self, room: Room, event: &str, data: &Value) {
        if let Some(bus) = &self.bus {
            bus.publish(Broadcast::Room {
                room,
                event: event.into(),
                payload: data.clone(),
            })
            .await;
        }
        self.local_emit(room, event, data).await;
    }
    async fn local_emit(&self, room: Room, event: &str, data: &Value) {
        let Some(ns) = self.io.of("/board") else {
            return;
        };
        stream::iter(ns.within(room.name()).sockets())
            .for_each_concurrent(8, |s| async move {
                let Some(session) = s.extensions.get::<Session>() else {
                    return;
                };
                if !valid(&s, &self.db, self.auth.as_ref()).await {
                    return;
                }
                match room.can_read(session.id, &self.db).await {
                    Ok(true) => {
                        let _ = s.emit(event, data);
                    }
                    Ok(false) => s.leave(room.name()),
                    Err(err) => eprintln!("Board room lookup failed: {err}"),
                }
            })
            .await;
    }
}
