//! The RAG administration surface on the embedded engine.
//!
//! Every route here used to be absent on SQLite: the router was mounted only when a
//! PostgreSQL pool existed, so an operator on the embedded engine got a 404 for
//! `GET /api/v2/rag/config`. The unit tests in `sqlite::rag_config` pin the storage
//! rules; this file pins the thing those tests cannot - that the routes are mounted,
//! that they read the embedded tables, and that the status route reports the same
//! fields with the same meanings as the PostgreSQL one.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use blinko_core::RequestContext;
use blinko_infra::sqlite::database::SqliteDatabase;
use blinko_native::{database_handle::DatabaseHandle, rag};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const OWNER: i64 = 1;

struct Fixture {
    app: Router,
    pool: sqlx::SqlitePool,
}

async fn fixture(role: &str) -> Fixture {
    let directory = std::env::temp_dir().join(format!("blinko-rag-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let path = directory.join("rag.db");
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    sqlx::query::<sqlx::Sqlite>(
        r#"INSERT INTO "accounts"("id","name","password") VALUES(?,'owner','x')"#,
    )
    .bind(OWNER)
    .execute(database.pool())
    .await
    .expect("account");
    for content in ["first note", "second note"] {
        sqlx::query::<sqlx::Sqlite>(r#"INSERT INTO "notes"("content","accountId") VALUES(?,1)"#)
            .bind(content)
            .execute(database.pool())
            .await
            .expect("note");
    }

    let app = rag::router(DatabaseHandle::Sqlite(database.pool().clone())).layer(axum::Extension(
        RequestContext::authenticated(uuid::Uuid::nil(), OWNER, role),
    ));
    Fixture {
        app,
        pool: database.pool().clone(),
    }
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

fn update(enabled: bool) -> Value {
    json!({
        "enabled": enabled,
        "protocol": "openai-compatible",
        "base_url": "https://example.test/v1",
        "model": "text-embedding-3-small",
        "dimensions": 1536,
        "timeout_ms": 60000,
        "api_key": "secret",
    })
}

/// A fresh instance must answer with defaults rather than 404: this is the route the
/// settings page calls on load.
#[tokio::test]
async fn config_reads_defaults_before_anything_is_saved() {
    let fixture = fixture("superadmin").await;
    let (status, body) = send(&fixture.app, "GET", "/api/v2/rag/config", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body["enabled"], json!(false));
    assert_eq!(body["dimensions"], json!(1536));
    assert_eq!(body["has_api_key"], json!(false));
    assert_eq!(body["protocol"], json!("openai-compatible"));
}

/// Saving must echo what was stored and never the key itself.
#[tokio::test]
async fn config_update_stores_without_echoing_the_key() {
    let fixture = fixture("superadmin").await;
    let (status, body) = send(
        &fixture.app,
        "PUT",
        "/api/v2/rag/config",
        Some(update(true)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body["enabled"], json!(true));
    assert_eq!(body["model"], json!("text-embedding-3-small"));
    assert_eq!(body["has_api_key"], json!(true));
    assert!(
        !body.to_string().contains("secret"),
        "the response must not carry the API key back: {body}"
    );

    let (status, body) = send(&fixture.app, "GET", "/api/v2/rag/config", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["model"], json!("text-embedding-3-small"));
}

/// The status route has to count the library and report the configured-but-unbuilt
/// state, because the UI decides whether to offer "rebuild" from exactly this.
#[tokio::test]
async fn status_counts_the_library_and_reports_the_desired_generation() {
    let fixture = fixture("superadmin").await;
    let (status, body) = send(&fixture.app, "GET", "/api/v2/rag/status", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body["state"], json!("unconfigured"));
    assert_eq!(body["total_notes"], json!(2));
    assert_eq!(body["active_generation"], json!(null));

    send(
        &fixture.app,
        "PUT",
        "/api/v2/rag/config",
        Some(update(true)),
    )
    .await;
    let (status, body) = send(&fixture.app, "GET", "/api/v2/rag/status", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body["state"], json!("configured"));
    assert!(
        body["desired_generation"].as_i64().is_some(),
        "a saved configuration must have a desired generation: {body}"
    );
    assert_eq!(
        body["active_generation"],
        json!(null),
        "nothing serves queries before the first rebuild: {body}"
    );
}

/// Starting a rebuild must create a `building` generation and leave the active one
/// alone; the scan job has to exist for the worker to claim it.
#[tokio::test]
async fn rebuild_starts_a_building_generation() {
    let fixture = fixture("superadmin").await;
    send(
        &fixture.app,
        "PUT",
        "/api/v2/rag/config",
        Some(update(true)),
    )
    .await;
    let before = send(&fixture.app, "GET", "/api/v2/rag/status", None)
        .await
        .1;
    let desired = before["desired_generation"].as_i64().expect("desired");

    let (status, body) = send(&fixture.app, "POST", "/api/v2/rag/rebuild", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    let generation = body["generation_id"].as_i64().expect("generation id");
    assert_ne!(generation, desired, "a rebuild writes a new generation");

    let (status, body) = send(&fixture.app, "GET", "/api/v2/rag/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["desired_generation"], json!(generation));
    assert_eq!(body["state"], json!("building"));
    assert_eq!(body["active_generation"], json!(null));

    let jobs: i64 = sqlx::query_scalar::<sqlx::Sqlite, i64>(
        r#"SELECT count(*) FROM "jobs" WHERE "kind"='embedding.rebuild'"#,
    )
    .fetch_one(&fixture.pool)
    .await
    .expect("jobs");
    assert_eq!(jobs, 1, "the scan job must exist for a worker to claim");

    let (status, _) = send(&fixture.app, "POST", "/api/v2/rag/rebuild/cancel", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// `cancel` must not be a 404 or a 500 on an instance with nothing running.
#[tokio::test]
async fn cancel_is_idempotent() {
    let fixture = fixture("superadmin").await;
    let (status, _) = send(&fixture.app, "POST", "/api/v2/rag/rebuild/cancel", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// A query with embedding disabled says exactly that, as a 503 the UI can show,
/// rather than a 500 with a database error in it.
#[tokio::test]
async fn search_reports_a_disabled_index_with_a_reason() {
    let fixture = fixture("superadmin").await;
    let (status, body) = send(
        &fixture.app,
        "POST",
        "/api/v2/rag/search",
        Some(json!({"query": "note", "top_k": 5})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "got {body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|text| text.contains("embedding is disabled")),
        "the reason must name the cause: {body}"
    );
}

/// Every route in this file is administrator-only; a regular account must not read
/// the key presence or start a rebuild.
#[tokio::test]
async fn non_admins_are_refused() {
    let fixture = fixture("user").await;
    for (method, uri) in [
        ("GET", "/api/v2/rag/config"),
        ("GET", "/api/v2/rag/status"),
        ("POST", "/api/v2/rag/rebuild"),
        ("POST", "/api/v2/rag/rebuild/resume"),
        ("POST", "/api/v2/rag/rebuild/cancel"),
    ] {
        let (status, _) = send(&fixture.app, method, uri, None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {uri} must refuse a non-admin"
        );
    }
}
