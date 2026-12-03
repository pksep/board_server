use super::*;
const LOCAL: &str = "local-development-token-at-least-32-bytes";
const ADMIN: &str = r#"INSERT INTO users(id,login,initial,service_number,role,"createdAt","updatedAt") VALUES(1,'Admin.A.A','Admin','001','admin',now(),now());"#;
fn development() -> Development {
    Development {
        key: LOCAL.into(),
        user: Some(1),
        scopes: ["projects:read", "projects:update"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}
fn bearer(token: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    h
}
db_case!(configured_local_user_and_scopes, ADMIN, |db| {
    let p = Probe::new(db).await?;
    let a = actor_with(
        &p.app,
        &bearer(LOCAL),
        "127.0.0.1:9999".parse()?,
        Some(&development()),
    )
    .await?;
    assert_eq!(a.client, "local-development");
    assert_eq!(a.session.id, 1);
    assert_eq!(a.session.access_token.as_deref(), Some(LOCAL));
    assert_eq!(a.scopes, development().scopes);
    assert!(p.erp.at("/api/auth/check", Method::POST).is_empty());
});
db_case!(remote_peer_cannot_use_local_key, ADMIN, |db| {
    let p = Probe::new(db).await?;
    p.erp.permission.store(2, Ordering::SeqCst);
    let result = actor_with(
        &p.app,
        &bearer(LOCAL),
        "10.0.0.10:9999".parse()?,
        Some(&development()),
    )
    .await;
    assert_eq!(result.err().unwrap().0, 401);
    assert_eq!(
        p.erp.at("/api/auth/check", Method::POST)[0].body,
        json!({"token":LOCAL})
    );
});
db_case!(
    erp_audience_and_scope,
    "SELECT setval('users_id_seq',7,false)",
    |db| {
        let p = Probe::new(db).await?;
        let a = actor_with(&p.app, &bearer("token"), "127.0.0.1:9999".parse()?, None).await?;
        assert_eq!(a.client, "codex");
        assert_eq!(a.session.id, 7);
        assert_eq!(a.session.access_token.as_deref(), Some("token"));
        assert!(a.scopes.contains("projects:read"));
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT erp_id FROM users WHERE id=7")
                .fetch_one(db)
                .await?,
            "77"
        );
    }
);
db_case!(ordinary_erp_token_rejected, "", |db| {
    let p = Probe::new(db).await?;
    p.erp.permission.store(1, Ordering::SeqCst);
    assert_eq!(
        actor_with(&p.app, &bearer("token"), "127.0.0.1:9999".parse()?, None)
            .await
            .err()
            .unwrap()
            .0,
        401
    );
});
db_case!(missing_token_metadata_challenge, "", |db| {
    let p = Probe::new(db).await?;
    let e = actor_with(&p.app, &HeaderMap::new(), "127.0.0.1:9999".parse()?, None)
        .await
        .err()
        .unwrap();
    let r = authentication_challenge(e, &metadata_url("https://board.example/mcp/projects/"));
    assert_eq!(r.status(), 401);
    assert_eq!(
        r.headers()[header::WWW_AUTHENTICATE],
        r#"Bearer resource_metadata="https://board.example/.well-known/oauth-protected-resource/mcp/projects""#
    );
});
macro_rules! denied{($name:ident,$tool:literal,$scope:literal)=>{db_case!($name,SETUP,|db|{
 let mut p=Probe::new(db).await?;p.actor=actor_with(&p.app,&bearer("token"),"127.0.0.1:9999".parse()?,None).await?;
 let (status,h,_)=p.rpc("tools/call",json!({"name":$tool})).await?;assert_eq!(status,403);assert_eq!(h[header::WWW_AUTHENTICATE],concat!("Bearer error=\"insufficient_scope\", scope=\"",$scope,"\""));
});};}
denied!(
    delete_requires_delete_scope,
    "projects_delete",
    "projects:delete"
);
denied!(
    task_creation_requires_update,
    "tasks_create",
    "projects:update"
);
