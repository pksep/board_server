use crate::auth::{Auth, Session};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use socketioxide::{
    SocketIo,
    extract::{Data, SocketRef},
    layer::SocketIoLayer,
};
use sqlx::PgPool;
use std::time::Duration;

#[derive(Clone)]
pub struct Realtime {
    io: SocketIo,
    db: PgPool,
    auth: Auth,
}

#[derive(Clone, Copy)]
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

async fn valid(socket: &SocketRef, db: &PgPool, auth: &Auth) -> bool {
    let Some(session) = socket.extensions.get::<Session>() else {
        return false;
    };
    match auth.socket_session(db, &socket.req_parts().headers).await {
        Ok(current) if current.id == session.id => true,
        Err(e) if e.0.is_server_error() => false,
        _ => {
            let _ = socket.emit("auth:revoked", &());
            let _ = socket.clone().disconnect();
            false
        }
    }
}

impl Realtime {
    pub async fn close(&self) {
        self.io.close().await;
    }

    pub fn new(db: PgPool, auth: Auth, path: String) -> (SocketIoLayer, Self) {
        let (layer, io) = SocketIo::builder().req_path(path).build_layer();
        let service = Self {
            io: io.clone(),
            auth: auth.clone(),
            db: db.clone(),
        };
        io.ns("/board",move|socket:SocketRef|{
            let (db,auth)=(db.clone(),auth.clone());
            async move {
                let Ok(session)=auth.socket_session(&db,&socket.req_parts().headers).await else{
                    let _=socket.disconnect();return
                };
                socket.join(format!("user:{}",session.id));
                socket.extensions.insert(session.clone());
                for (key,is_board,join) in [("board:join",true,true),("board:leave",true,false),("project:join",false,true),("project:leave",false,false)] {
                    let (db,auth)=(db.clone(),auth.clone());
                    let user_id=session.id;
                    socket.on(key,move|s:SocketRef,Data(body):Data<Value>|{
                        let (db,auth)=(db.clone(),auth.clone());
                        async move {
                            let field=if is_board{"boardId"}else{"projectId"};
                            let Some(id)=body[field].as_i64().and_then(|i|i32::try_from(i).ok()).filter(|i|*i>0) else{
                                let _=s.emit("error",&json!({"message":format!("{field} is required and must be a number")}));return
                            };
                            let room=if is_board{Room::Board(id)}else{Room::Project(id)};
                            if join {
                                if !valid(&s,&db,&auth).await{return}
                                if !room.can_read(user_id,&db).await.unwrap_or(false){
                                    let _=s.emit("error",&json!({"message":if is_board{"Доска не найдена"}else{"Проект не найден"}}));return
                                }
                                s.join(room.name());
                            }else{s.leave(room.name());}
                            let event=match(is_board,join){(true,true)=>"board:joined",(true,false)=>"board:left",(false,true)=>"project:joined",(false,false)=>"project:left"};
                            let _=s.emit(event,&json!({(field):id}));
                        }
                    });
                }
                let _=socket.emit("activity:ready",&());
            }
        });
        if service.auth.central_enabled() {
            let watcher = service.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    if let Some(ns) = watcher.io.of("/board") {
                        let service = &watcher;
                        stream::iter(ns.sockets())
                            .for_each_concurrent(8, |s| async move {
                                valid(&s, &service.db, &service.auth).await;
                            })
                            .await;
                    }
                }
            });
        }
        (layer, service)
    }

    pub async fn board(&self, id: i32, event: &'static str, data: &Value) {
        self.emit(Room::Board(id), event, data).await;
    }
    pub async fn relocated(&self, source: i32, destination: i32, tasks: &[i32], payload: &Value) {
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
                if !valid(&socket, &self.db, &self.auth).await {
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
    pub async fn activity(&self, users: &[i32], read_only: bool, event: i32) {
        let payload = if read_only {
            json!({"readOnly":true})
        } else {
            json!({"eventId":event})
        };
        if !users.is_empty() {
            self.notify(Some(users), "activity:changed", &payload).await;
        }
        if !read_only {
            self.notify(None, "activity:general-changed", &payload)
                .await;
        }
    }
    async fn notify(&self, users: Option<&[i32]>, event: &'static str, payload: &Value) {
        if let Some(ns) = self.io.of("/board") {
            stream::iter(ns.sockets())
                .for_each_concurrent(8, |s| async move {
                    if users.is_none_or(|ids| {
                        s.extensions
                            .get::<Session>()
                            .is_some_and(|u| ids.contains(&u.id))
                    }) && valid(&s, &self.db, &self.auth).await
                    {
                        let _ = s.emit(event, payload);
                    }
                })
                .await;
        }
    }
    pub async fn project(&self, id: i32, event: &'static str, data: &Value) {
        self.emit(Room::Project(id), event, data).await;
    }
    async fn emit(&self, room: Room, event: &'static str, data: &Value) {
        let Some(ns) = self.io.of("/board") else {
            return;
        };
        stream::iter(ns.within(room.name()).sockets())
            .for_each_concurrent(8, |s| async move {
                let Some(session) = s.extensions.get::<Session>() else {
                    return;
                };
                if !valid(&s, &self.db, &self.auth).await {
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
