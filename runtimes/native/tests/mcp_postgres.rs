use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
    ports::auth::{AccountRepository, TokenService},
};
use blinko_infra::{
    attachments::PostgresAttachmentRepository,
    auth::{
        LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier,
        PostgresAccountRepository, load_or_create_jwt_secret,
    },
    comments::PostgresCommentRepository,
    config::AppConfig,
    notes::PostgresNoteRepository,
    postgres::Database,
    references::PostgresReferenceRepository,
    setup::PostgresSetupRepository,
    share::PostgresShareRepository,
    storage::LocalStorage,
    tags::PostgresTagRepository,
};
use blinko_native::{AppServices, AppState, build_router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn rpc(
    app: &axum::Router,
    token: &str,
    path: &str,
    session: Option<&str>,
    body: Value,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18");
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
async fn call(app: &axum::Router, token: &str, session: &str, name: &str, args: Value) -> Value {
    let response=rpc(app,token,"/mcp",Some(session),json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":name,"arguments":args}})).await;
    assert_eq!(response.0, StatusCode::OK);
    response.2["result"].clone()
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL 14+ with pgvector"]
async fn mcp_real_auth_services_permissions_and_atomic_bulk_recycle() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let account_id: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES ($1,'superadmin') RETURNING id")
            .bind(format!("mcp-owner-{}", uuid::Uuid::new_v4()))
            .fetch_one(database.pool())
            .await
            .unwrap();
    let other_id: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES ($1) RETURNING id")
        .bind(format!("mcp-other-{}", uuid::Uuid::new_v4()))
        .fetch_one(database.pool())
        .await
        .unwrap();
    let secret = load_or_create_jwt_secret(database.pool()).await.unwrap();
    let tokens = LegacyJwtTokenService::new(secret);
    let repository = PostgresAccountRepository::new(database.pool().clone());
    let owner = repository
        .find_by_id(account_id.into())
        .await
        .unwrap()
        .unwrap();
    let other = repository
        .find_by_id(other_id.into())
        .await
        .unwrap()
        .unwrap();
    let token = tokens.issue_session(&owner, false).unwrap();
    let foreign_token = tokens.issue_session(&other, false).unwrap();
    let readonly = tokens
        .issue_api_token(&owner, Some(&["notes.list".into()]))
        .unwrap();
    let empty = tokens.issue_api_token(&owner, Some(&[])).unwrap();
    let jwt_secret = load_or_create_jwt_secret(database.pool())
        .await
        .expect("load JWT secret");
    let auth = Arc::new(AuthService::new(
        Arc::new(PostgresAccountRepository::new(database.pool().clone())),
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new(jwt_secret)),
    ));
    let storage_root =
        std::env::temp_dir().join(format!("blinko-facade-resources-{}", uuid::Uuid::new_v4()));
    let attachments = Arc::new(AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(database.pool().clone())),
        Arc::new(LocalStorage::new(&storage_root, 8 * 1024 * 1024)),
    ));
    let setup = Arc::new(SetupService::new(
        Arc::new(PostgresSetupRepository::new(database.pool().clone())),
        Arc::new(LegacyPasswordHasher),
    ));

    let comments = Arc::new(CommentService::new(Arc::new(
        PostgresCommentRepository::new(database.pool().clone()),
    )));
    let notes = Arc::new(NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    ))));
    let references = Arc::new(ReferenceService::new(Arc::new(
        PostgresReferenceRepository::new(database.pool().clone()),
    )));
    let shares = Arc::new(ShareService::new(Arc::new(PostgresShareRepository::new(
        database.pool().clone(),
    ))));

    let tags = Arc::new(
        TagService::new(Arc::new(PostgresTagRepository::new(
            database.pool().clone(),
        )))
        .with_notes(notes.clone()),
    );

    let app = build_router(AppState::new(
        blinko_native::RuntimeDatabase::Postgres(database.clone()),
        PlatformCapabilities::native(),
        "blinko-rust-test",
        AppServices::new(
            auth,
            attachments,
            comments,
            notes.clone(),
            references,
            shares,
            tags,
        ),
        setup,
    ));

    let handshake = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"postgres-test","version":"1"}}});
    assert_eq!(
        rpc(&app, "invalid", "/mcp", None, handshake.clone())
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let response = rpc(&app, &token, "/api/mcp", None, handshake).await;
    assert_eq!(response.0, StatusCode::OK);
    let session = response.1["mcp-session-id"].to_str().unwrap();
    rpc(
        &app,
        &token,
        "/mcp",
        Some(session),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    assert_eq!(
        rpc(
            &app,
            &foreign_token,
            "/mcp",
            Some(session),
            json!({"jsonrpc":"2.0","id":2,"method":"ping"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    for route in ["/sse", "/messages"] {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(if route == "/sse" { "GET" } else { "POST" })
                    .uri(route)
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_IMPLEMENTED);
    }
    // A restricted tool token must not obtain broader permissions from another
    // canonical/legacy endpoint, including query-token authentication.
    for (method, path, body) in [
        (
            "POST",
            "/api/v2/notes",
            json!({"content":"scope bypass","note_type":0}),
        ),
        ("GET", "/api/v2/auth/profile", Value::Null),
        ("GET", "/api/v2/ai/organization/settings", Value::Null),
        ("GET", "/api/v2/notes/1/organization", Value::Null),
        (
            "POST",
            "/api/v2/notes/1/organization",
            json!({"model_id":null}),
        ),
        (
            "POST",
            "/api/trpc/notes.upsert",
            json!({"json":{"content":"scope bypass","type":0}}),
        ),
        ("GET", "/api/auth/profile", Value::Null),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {readonly}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/trpc/notes.upsert?token={readonly}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"json":{"content":"query-token bypass","type":0}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    let created = call(
        &app,
        &token,
        session,
        "upsertBlinko",
        json!({"content":"mcp unique #test","type":"note"}),
    )
    .await;
    assert_eq!(created["isError"], false);
    let note = created["structuredContent"]["id"].as_i64().unwrap();
    assert_eq!(created["structuredContent"]["type"], 1);
    sqlx::query("UPDATE notes SET \"sharePassword\"='sensitive-not-returned' WHERE id=$1")
        .bind(note as i32)
        .execute(database.pool())
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM \"tagsToNote\" WHERE \"noteId\"=$1")
        .bind(note as i32)
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    let listed = rpc(
        &app,
        &readonly,
        "/mcp",
        Some(session),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/list"}),
    )
    .await;
    assert_eq!(listed.2["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(listed.2["result"]["tools"][0]["name"], "searchBlinko");
    let listed = rpc(
        &app,
        &empty,
        "/mcp",
        Some(session),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/list"}),
    )
    .await;
    assert!(listed.2["result"]["tools"].as_array().unwrap().is_empty());
    let read = call(
        &app,
        &readonly,
        session,
        "searchBlinko",
        json!({"searchText":"mcp unique","type":1,"days":1}),
    )
    .await;
    assert_eq!(read["isError"], false);
    assert_eq!(read["structuredContent"]["notes"][0]["id"], note);
    assert!(!read.to_string().contains("sensitive-not-returned"));
    assert!(
        read["structuredContent"]["notes"][0]
            .get("accountId")
            .is_none()
    );
    for restricted in [&readonly, &empty] {
        assert_eq!(
            call(
                &app,
                restricted,
                session,
                "updateBlinko",
                json!({"id":note,"content":"forbidden"})
            )
            .await["isError"],
            true
        );
    }
    assert_eq!(
        call(&app, &empty, session, "searchBlinko", json!({})).await["isError"],
        true
    );
    assert_eq!(
        call(
            &app,
            &token,
            session,
            "upsertBlinko",
            json!({"content":"inject","token":foreign_token})
        )
        .await["isError"],
        true
    );
    let updated=call(&app,&token,session,"updateBlinko",json!({"id":note,"content":"mcp updated #test","type":"todo","isArchived":true,"isRecycle":true})).await;
    assert_eq!(updated["structuredContent"]["type"], 2);
    assert_eq!(updated["structuredContent"]["isArchived"], false);
    assert_eq!(updated["structuredContent"]["isRecycle"], false);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM \"noteHistory\" WHERE \"noteId\"=$1")
        .bind(note as i32)
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        call(
            &app,
            &token,
            session,
            "createComment",
            json!({"noteId":note,"content":"mcp comment"})
        )
        .await["structuredContent"]["success"],
        true
    );
    let foreign = notes
        .create(
            other_id.into(),
            &blinko_core::domain::note::NewNote {
                content: "foreign secret".into(),
                is_share: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for (name, args) in [
        ("updateBlinko", json!({"id":foreign.id,"content":"evil"})),
        (
            "createComment",
            json!({"noteId":foreign.id,"content":"evil"}),
        ),
        ("deleteBlinko", json!({"ids":[foreign.id]})),
    ] {
        assert_eq!(
            call(&app, &token, session, name, args).await["isError"],
            true
        );
    }
    blinko_infra::webhook::update_webhook_config(
        database.pool(),
        Some("http://127.0.0.1:1/hook".into()),
        Some("mcp-test-signing-key".into()),
        true,
    )
    .await
    .unwrap();
    blinko_infra::rag::config::update(
        database.pool(),
        blinko_infra::rag::config::Config {
            enabled: true,
            model: "fixture".into(),
            dimensions: 2,
            base_url: "http://127.0.0.1:1/v1".into(),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    let generation = blinko_infra::rag::rebuild::start(database.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO note_embeddings(generation_id,note_id,chunk_index,revision,content_hash,content,dimensions,embedding) SELECT $1,id,0,revision,md5(content),content,2,'[1,0]'::vector FROM notes WHERE id=$2").bind(generation).bind(note as i32).execute(database.pool()).await.unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(
        call(
            &app,
            &token,
            session,
            "deleteBlinko",
            json!({"ids":[note,foreign.id]})
        )
        .await["isError"],
        true
    );
    assert!(
        !notes
            .detail(account_id.into(), note)
            .await
            .unwrap()
            .is_recycle
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs")
            .fetch_one(database.pool())
            .await
            .unwrap(),
        before
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_embeddings WHERE note_id=$1")
            .bind(note as i32)
            .fetch_one(database.pool())
            .await
            .unwrap(),
        1
    );
    let second = notes
        .create(
            account_id.into(),
            &blinko_core::domain::note::NewNote {
                content: "second mcp".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind='webhook.delivery'")
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(
        call(
            &app,
            &token,
            session,
            "deleteBlinko",
            json!({"ids":[second.id,note,note]})
        )
        .await["isError"],
        false
    );
    assert!(
        notes
            .detail(account_id.into(), note)
            .await
            .unwrap()
            .is_recycle
    );
    assert!(
        notes
            .detail(account_id.into(), second.id)
            .await
            .unwrap()
            .is_recycle
    );
    assert!(
        !notes
            .detail(other_id.into(), foreign.id)
            .await
            .unwrap()
            .is_recycle
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_embeddings WHERE note_id=$1")
            .bind(note as i32)
            .fetch_one(database.pool())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs WHERE kind='webhook.delivery'")
            .fetch_one(database.pool())
            .await
            .unwrap(),
        before + 2
    );
    let read = call(
        &app,
        &token,
        session,
        "searchBlinko",
        json!({"isRecycle":true}),
    )
    .await;
    assert!(
        read["structuredContent"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == note)
    );
    sqlx::query("UPDATE accounts SET role='user' WHERE id=$1")
        .bind(account_id)
        .execute(database.pool())
        .await
        .unwrap();
    assert_eq!(
        rpc(
            &app,
            &token,
            "/mcp",
            Some(session),
            json!({"jsonrpc":"2.0","id":3,"method":"ping"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    blinko_infra::webhook::update_webhook_config(database.pool(), None, None, false)
        .await
        .unwrap();
    blinko_infra::rag::rebuild::cancel(database.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE rag_settings SET enabled=false WHERE id=1")
        .execute(database.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM accounts WHERE id=ANY($1)")
        .bind(vec![account_id, other_id])
        .execute(database.pool())
        .await
        .unwrap();
    std::fs::remove_dir_all(storage_root).ok();
}
