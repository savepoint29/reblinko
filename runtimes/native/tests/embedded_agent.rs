//! The agent surface on the embedded engine.
//!
//! Scope note: this covers conversation management and the explicit gap for remote MCP
//! tools. Starting a run needs a model provider, which is exercised at the repository
//! level in `embedded_agent_history` instead of pretending a fake provider here.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::sqlite::database::SqliteDatabase;
use blinko_native::{DatabaseHandle, agent};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn app() -> (Router, SqliteDatabase, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("blinko-agent-{}.db", uuid::Uuid::new_v4()));
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO accounts(id,name,nickname,password,role) VALUES(1,'owner','owner','x','superadmin')",
    )
    .execute(database.pool())
    .await
    .expect("creates the owner account");
    let handle = DatabaseHandle::Sqlite(database.pool().clone());
    let app = agent::router(handle).layer(axum::Extension(RequestContext::authenticated(
        uuid::Uuid::nil(),
        1,
        "superadmin",
    )));
    (app, database, path)
}

async fn body(response: axum::response::Response) -> serde_json::Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

#[tokio::test]
async fn conversations_are_created_and_listed() {
    let (app, database, path) = app().await;

    let created = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/ai/agent/conversations")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"title":"first"}"#))
                .expect("request"),
        )
        .await
        .expect("responds");
    assert_eq!(created.status(), StatusCode::OK, "creating must be allowed");
    let conversation = body(created).await;
    assert_eq!(conversation["mode"], serde_json::json!("agent"));

    let listed = app
        .oneshot(
            Request::builder()
                .uri("/api/v2/ai/agent/conversations")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("responds");
    assert_eq!(listed.status(), StatusCode::OK);
    let page = body(listed).await;
    let items = page["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        1,
        "the new conversation must be listed: {page}"
    );

    drop(database);
    let _ = std::fs::remove_file(&path);
}

/// The tool directory is a local read and must work without a provider.
#[tokio::test]
async fn the_tool_directory_is_available() {
    let (app, database, path) = app().await;
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v2/ai/agent/tools")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("responds");
    assert_eq!(response.status(), StatusCode::OK);
    let body = body(response).await;
    assert!(
        body["remote"].is_array(),
        "the directory must answer with a list: {body}"
    );

    drop(database);
    let _ = std::fs::remove_file(&path);
}

/// Remote MCP discovery has no embedded implementation. It must say so rather than
/// answer with an empty list, which would read as "this owner has no servers".
#[tokio::test]
async fn remote_discovery_reports_the_gap() {
    let (app, database, path) = app().await;
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/ai/agent/servers/1/tools")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("responds");

    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "an absent implementation must be visible, not silent"
    );

    drop(database);
    let _ = std::fs::remove_file(&path);
}
