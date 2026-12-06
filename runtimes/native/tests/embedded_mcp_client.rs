//! Remote MCP server management on the embedded engine.
//!
//! The transport, the origin policy and the tool loop were never engine-specific; the
//! server list was. These tests exercise what changed - the routes now answer from the
//! embedded tables - and deliberately stop before `discover`/`call`, which would need
//! a live MCP server on an approved origin. Those paths are transport code that the
//! PostgreSQL suite already covers, and the repository rules behind them are pinned in
//! `sqlite::mcp`.
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use blinko_core::RequestContext;
use blinko_infra::{mcp::client::Policy, sqlite::database::SqliteDatabase};
use blinko_native::{database_handle::DatabaseHandle, mcp_client};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const OWNER: i64 = 1;
const ORIGIN: &str = "https://mcp.example.test";

fn policy() -> Policy {
    Policy {
        allowed_origins: vec![ORIGIN.to_owned()],
    }
}

async fn fixture(role: &str) -> (Router, SqliteDatabase) {
    let directory = std::env::temp_dir().join(format!("blinko-mcp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let database = SqliteDatabase::open(directory.join("mcp.db").to_string_lossy().as_ref())
        .await
        .expect("opens");
    sqlx::query::<sqlx::Sqlite>(
        r#"INSERT INTO "accounts"("id","name","password") VALUES(?,'owner','x')"#,
    )
    .bind(OWNER)
    .execute(database.pool())
    .await
    .expect("account");
    let app =
        mcp_client::router_with_policy(DatabaseHandle::Sqlite(database.pool().clone()), policy())
            .layer(Extension(RequestContext::authenticated(
                uuid::Uuid::nil(),
                OWNER,
                role,
            )));
    (app, database)
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |value| {
            Body::from(serde_json::to_vec(&value).expect("serializes"))
        }))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

fn server(name: &str) -> Value {
    json!({
        "name": name,
        "url": format!("{ORIGIN}/mcp"),
        "token": "secret",
        "enabled": true,
    })
}

#[tokio::test]
async fn servers_round_trip_through_the_routes() {
    let (app, _database) = fixture("user").await;

    let (status, body) = send(&app, "GET", "/api/v2/mcp-client/servers", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body["servers"], json!([]));
    assert_eq!(
        body["legacy_import_available"],
        json!(false),
        "an embedded database has no Node-era mcpServers table: {body}"
    );
    assert_eq!(body["allowed_origins"], json!([ORIGIN]));

    let (status, created) = send(
        &app,
        "POST",
        "/api/v2/mcp-client/servers",
        Some(server("primary")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "got {created}");
    assert_eq!(created["name"], json!("primary"));
    assert_eq!(created["has_token"], json!(true));
    assert!(
        !created.to_string().contains("secret"),
        "the token must never be echoed back: {created}"
    );
    let id = created["id"].as_i64().expect("id");

    let (status, updated) = send(
        &app,
        "PUT",
        &format!("/api/v2/mcp-client/servers/{id}"),
        Some(json!({
            "name": "renamed",
            "url": format!("{ORIGIN}/mcp"),
            "enabled": false,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "got {updated}");
    assert_eq!(updated["name"], json!("renamed"));
    assert_eq!(updated["enabled"], json!(false));

    let (status, list) = send(&app, "GET", "/api/v2/mcp-client/servers", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["servers"].as_array().map(Vec::len), Some(1));

    let (status, _) = send(
        &app,
        "DELETE",
        &format!("/api/v2/mcp-client/servers/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = send(&app, "GET", "/api/v2/mcp-client/servers", None).await;
    assert_eq!(list["servers"], json!([]));
}

/// An origin that is not on the allow-list must be refused before anything is stored,
/// or a deployment would hold a server it can never connect to.
#[tokio::test]
async fn an_unapproved_origin_is_refused() {
    let (app, database) = fixture("user").await;
    let body = json!({
        "name": "elsewhere",
        "url": "https://not-allowed.example.test/mcp",
        "token": "secret",
        "enabled": true,
    });
    let (status, response) = send(&app, "POST", "/api/v2/mcp-client/servers", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "got {response}");
    let count: i64 =
        sqlx::query_scalar::<sqlx::Sqlite, i64>(r#"SELECT count(*) FROM "remote_mcp_servers""#)
            .fetch_one(database.pool())
            .await
            .expect("count");
    assert_eq!(count, 0, "a refused origin leaves no row behind");
}

#[tokio::test]
async fn audit_is_empty_until_something_runs() {
    let (app, _database) = fixture("user").await;
    let (status, body) = send(&app, "GET", "/api/v2/mcp-client/audit", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body["entries"], json!([]));
}

/// The legacy import is a superadmin-only migration from the Node schema. On the
/// embedded engine there is nothing to import, and that is an answer, not an error.
#[tokio::test]
async fn legacy_import_reports_nothing_to_import_on_the_embedded_engine() {
    let (app, _database) = fixture("superadmin").await;
    let (status, body) = send(&app, "POST", "/api/v2/mcp-client/legacy-import", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body["imported"], json!(0));
    assert_eq!(body["skipped"], json!([]));
}

#[tokio::test]
async fn legacy_import_still_requires_a_superadmin() {
    let (app, _database) = fixture("user").await;
    let (status, _) = send(&app, "POST", "/api/v2/mcp-client/legacy-import", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn anonymous_requests_are_refused() {
    let directory = std::env::temp_dir().join(format!("blinko-mcp-anon-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let database = SqliteDatabase::open(directory.join("mcp.db").to_string_lossy().as_ref())
        .await
        .expect("opens");
    let app =
        mcp_client::router_with_policy(DatabaseHandle::Sqlite(database.pool().clone()), policy())
            .layer(Extension(RequestContext::anonymous(uuid::Uuid::nil())));
    let (status, _) = send(&app, "GET", "/api/v2/mcp-client/servers", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
