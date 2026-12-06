//! The job status surface must work on the embedded engine.
//!
//! PostgreSQL answered it with one JSON aggregation; SQLite uses two queries, so this
//! test pins the shape callers depend on: counts per state, and recent rows newest
//! first.
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::sqlite::database::SqliteDatabase;
use blinko_native::job_status;
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn app() -> (Router, SqliteDatabase, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("blinko-jobs-{}.db", uuid::Uuid::new_v4()));
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    for (kind, state, attempts) in [
        ("probe.one", "pending", 0),
        ("probe.two", "pending", 0),
        ("probe.three", "succeeded", 2),
    ] {
        sqlx::query::<sqlx::Sqlite>(
            "INSERT INTO jobs(kind,payload,state,attempts,available_at) VALUES(?1,'{}',?2,?3,0)",
        )
        .bind(kind)
        .bind(state)
        .bind(attempts)
        .execute(database.pool())
        .await
        .expect("seeds a job");
    }
    let repository: Arc<dyn blinko_core::ports::job_status::JobStatusRepository> = Arc::new(
        blinko_infra::sqlite::job_status::SqliteStatusRepository(database.pool().clone()),
    );
    let app = job_status::router(repository).layer(axum::Extension(RequestContext::authenticated(
        uuid::Uuid::nil(),
        1,
        "superadmin",
    )));
    (app, database, path)
}

#[tokio::test]
async fn counts_and_recent_jobs_come_from_sqlite() {
    let (app, database, path) = app().await;
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v2/jobs")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("responds");
    assert_eq!(response.status(), StatusCode::OK);

    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(
        body["counts"]["pending"],
        serde_json::json!(2),
        "body: {body}"
    );
    assert_eq!(body["counts"]["succeeded"], serde_json::json!(1));

    let recent = body["recent"].as_array().expect("recent array");
    assert_eq!(recent.len(), 3);
    assert_eq!(
        recent[0]["kind"],
        serde_json::json!("probe.three"),
        "newest first"
    );
    assert_eq!(recent[0]["attempts"], serde_json::json!(2));

    drop(database);
    let _ = std::fs::remove_file(&path);
}
