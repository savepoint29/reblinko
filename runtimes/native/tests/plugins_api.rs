//! End-to-end HTTP integration tests for `/api/v2/plugins/*` scoped plugin documents (ADR 0035)
//! across both SQLite (always executed) and isolated PostgreSQL (`#[ignore]`).

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
    domain::{account::Account, plugin::MAX_PLUGIN_DOC_BYTES},
};
use blinko_infra::{
    auth::{LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier},
    config::AppConfig,
    storage::LocalStorage,
};
use blinko_native::{
    AppServices, AppState, build_router, database_handle::DatabaseHandle,
    runtime_database::RuntimeDatabase,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PASS: &str = "strong-plugin-pass-123";

async fn build_app(
    database_url: String,
    storage_root: std::path::PathBuf,
) -> (Router, RuntimeDatabase, Arc<AuthService>) {
    let mut config = AppConfig::for_test(database_url);
    config.storage_root = storage_root.to_string_lossy().into_owned();

    let database = RuntimeDatabase::connect(&config).await.unwrap();
    database.prepare_schema(true).await.unwrap();
    let repos = database.repositories().await.unwrap();
    let jwt_secret = database.jwt_secret().await.unwrap();

    let storage = Arc::new(LocalStorage::new(&storage_root, 10 * 1024 * 1024));
    let auth = Arc::new(AuthService::new(
        repos.accounts,
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new(jwt_secret)),
    ));
    let attachments = Arc::new(AttachmentService::new(repos.attachments, storage));
    let setup_service = Arc::new(SetupService::new(
        repos.setup,
        Arc::new(LegacyPasswordHasher),
    ));
    let comments = Arc::new(CommentService::new(repos.comments));
    let notes = Arc::new(NoteService::new(repos.notes));
    let references = Arc::new(ReferenceService::new(repos.references));
    let shares = Arc::new(ShareService::new(repos.shares));
    let tags = Arc::new(TagService::new(repos.tags).with_notes(notes.clone()));

    let state = AppState::new(
        database.clone(),
        PlatformCapabilities::native(),
        "blinko-plugins-test",
        AppServices::new(
            auth.clone(),
            attachments,
            comments,
            notes,
            references,
            shares,
            tags,
        ),
        setup_service,
    );
    (build_router(state), database, auth)
}

async fn json_req(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

async fn insert_second_account(database: &RuntimeDatabase) -> Account {
    match database.handle() {
        DatabaseHandle::Postgres(pool) => {
            let id: i32 = sqlx::query_scalar(
                r#"INSERT INTO "accounts"("name", "nickname", "password", "role", "loginType") VALUES('bob', 'Bob', 'pbkdf2:a:b', 'user', 'local') RETURNING "id""#,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            Account {
                id: i64::from(id),
                auth_version: 0,
                name: "bob".into(),
                nickname: "Bob".into(),
                password_hash: "pbkdf2:a:b".into(),
                image: String::new(),
                api_token: String::new(),
                role: "user".into(),
                login_type: "local".into(),
            }
        }
        DatabaseHandle::Sqlite(pool) => {
            let id: i64 = sqlx::query_scalar(
                r#"INSERT INTO accounts(name, nickname, password, role, "loginType") VALUES('bob', 'Bob', 'pbkdf2:a:b', 'user', 'local') RETURNING id"#,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            Account {
                id,
                auth_version: 0,
                name: "bob".into(),
                nickname: "Bob".into(),
                password_hash: "pbkdf2:a:b".into(),
                image: String::new(),
                api_token: String::new(),
                role: "user".into(),
                login_type: "local".into(),
            }
        }
    }
}

async fn exercise_plugin_documents_api(
    app: &Router,
    database: &RuntimeDatabase,
    auth: &Arc<AuthService>,
) {
    // 1. Unauthenticated requests are rejected
    let (st, _) = json_req(app, Method::GET, "/api/v2/plugins/documents", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 2. Setup admin Alice and secondary user Bob
    let (st, init) = json_req(
        app,
        Method::POST,
        "/api/v2/setup/initialize",
        None,
        Some(json!({ "name": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let alice_token = init["token"].as_str().unwrap().to_owned();

    let bob = insert_second_account(database).await;
    let bob_token = auth.issue_session_for_account(&bob).unwrap().token;

    // 3. Invalid plugin_id, doc_key, or oversized document return 400 Bad Request
    let (st, _) = json_req(
        app,
        Method::PUT,
        "/api/v2/plugins/INVALID_UPPER/documents/settings",
        Some(&alice_token),
        Some(json!({ "content": { "ok": true } })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = json_req(
        app,
        Method::PUT,
        "/api/v2/plugins/blinko.word-stats/documents/bad..key",
        Some(&alice_token),
        Some(json!({ "content": { "ok": true } })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = json_req(
        app,
        Method::PUT,
        "/api/v2/plugins/blinko.word-stats/documents/huge",
        Some(&alice_token),
        Some(json!({ "content": { "blob": "x".repeat(MAX_PLUGIN_DOC_BYTES) } })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Upsert, read, update, and list for Alice
    let (st, doc) = json_req(
        app,
        Method::PUT,
        "/api/v2/plugins/blinko.word-stats/documents/settings",
        Some(&alice_token),
        Some(json!({ "content": { "wpm": 220, "showEditorFooter": true } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(doc["plugin_id"], "blinko.word-stats");
    assert_eq!(doc["doc_key"], "settings");
    assert_eq!(doc["content"]["wpm"], 220);

    let (st, fetched) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/blinko.word-stats/documents/settings",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fetched["content"]["wpm"], 220);

    // 5. Cross-account isolation: Bob cannot read, list, or delete Alice's plugin documents
    let (st, _) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/blinko.word-stats/documents/settings",
        Some(&bob_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, bob_list) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/documents",
        Some(&bob_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_list["items"].as_array().unwrap().len(), 0);

    let (st, _) = json_req(
        app,
        Method::DELETE,
        "/api/v2/plugins/blinko.word-stats/documents/settings",
        Some(&bob_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Alice's document is untouched
    let (st, still_there) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/blinko.word-stats/documents/settings",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(still_there["content"]["wpm"], 220);

    // 6. Store second plugin document and verify filtered list + delete single + purge plugin
    let (st, _) = json_req(
        app,
        Method::PUT,
        "/api/v2/plugins/blinko.themes/documents/active",
        Some(&alice_token),
        Some(json!({ "content": { "themeId": "nord-frost" } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, all_docs) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/documents",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(all_docs["items"].as_array().unwrap().len(), 2);

    let (st, filtered) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/documents?plugin_id=blinko.themes",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["doc_key"], "active");

    let (st, _) = json_req(
        app,
        Method::DELETE,
        "/api/v2/plugins/blinko.word-stats/documents",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/blinko.word-stats/documents/settings",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Theme document remains intact
    let (st, theme) = json_req(
        app,
        Method::GET,
        "/api/v2/plugins/blinko.themes/documents/active",
        Some(&alice_token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(theme["content"]["themeId"], "nord-frost");
}

#[tokio::test]
async fn sqlite_plugin_documents_http_api() {
    let dir = std::env::temp_dir().join(format!("blinko-plugins-sqlite-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (app, database, auth) = build_app(
        format!("sqlite:{}", dir.join("test.db").display()),
        dir.join("files"),
    )
    .await;
    exercise_plugin_documents_api(&app, &database, &auth).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn unauthenticated_malformed_json_returns_401_before_body_parse() {
    let dir = std::env::temp_dir().join(format!("blinko-auth-order-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (app, _database, _auth) = build_app(
        format!("sqlite:{}", dir.join("test.db").display()),
        dir.join("files"),
    )
    .await;

    let cases = [
        (
            Method::PUT,
            "/api/v2/plugins/blinko.word-stats/documents/settings",
            None,
            Body::empty(),
        ),
        (
            Method::PUT,
            "/api/v2/plugins/blinko.word-stats/documents/settings",
            Some("application/json"),
            Body::from("{not-json"),
        ),
        (
            Method::POST,
            "/api/v2/notes",
            None,
            Body::from("plain text"),
        ),
        (
            Method::POST,
            "/api/v2/notes",
            Some("application/json"),
            Body::from("{}"),
        ),
        (
            Method::PATCH,
            "/api/v2/notes/1",
            Some("application/json"),
            Body::from("{invalid"),
        ),
        (Method::PUT, "/api/v2/webhooks/config", None, Body::empty()),
    ];

    for (method, uri, content_type, body) in cases {
        let mut req = Request::builder().method(method.clone()).uri(uri);
        if let Some(ct) = content_type {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 before body parse for {method} {uri} (content-type={content_type:?})"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL database"]
async fn postgres_plugin_documents_http_api() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be set");
    let dir = std::env::temp_dir().join(format!("blinko-plugins-pg-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (app, database, auth) = build_app(url, dir.join("files")).await;
    exercise_plugin_documents_api(&app, &database, &auth).await;
    let _ = std::fs::remove_dir_all(&dir);
}
