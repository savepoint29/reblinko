//! The organization form must work on the embedded engine, not only PostgreSQL.
//!
//! The router used to take a `PgPool`, and its payload types live in `blinko-infra`, so
//! this slice is a port plus proof: read the defaults, change one setting, read it back.
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::sqlite::database::SqliteDatabase;
use blinko_native::organization;
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn app() -> (Router, SqliteDatabase, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("blinko-org-{}.db", uuid::Uuid::new_v4()));
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    // The settings row has a foreign key to the account, so the owner has to exist.
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO accounts(id,name,nickname,password,role) VALUES(1,'owner','owner','x','user')",
    )
    .execute(database.pool())
    .await
    .expect("creates the owner account");

    let store: Arc<dyn blinko_infra::organization::OrganizationStore> = Arc::new(
        blinko_infra::sqlite::organization::Repository::new(database.pool().clone()),
    );
    let app = organization::router(store).layer(axum::Extension(RequestContext::authenticated(
        uuid::Uuid::nil(),
        1,
        "user",
    )));
    (app, database, path)
}

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("json body")
}

#[tokio::test]
async fn settings_round_trip_on_sqlite() {
    let (app, database, path) = app().await;

    let read = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v2/ai/organization/settings")
                .header("authorization", "Bearer test")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("responds");
    assert_eq!(read.status(), StatusCode::OK);
    let defaults = body_json(read).await;
    assert_eq!(defaults["tags"], serde_json::json!(true));

    let write = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v2/ai/organization/settings")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "version": defaults["version"],
                        "automatic": false,
                        "tags": false,
                        "summary": true,
                        "model_id": null
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("responds");
    assert_eq!(write.status(), StatusCode::OK, "the write must be accepted");

    let reread = app
        .oneshot(
            Request::builder()
                .uri("/api/v2/ai/organization/settings")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("responds");
    let updated = body_json(reread).await;
    assert_eq!(
        updated["tags"],
        serde_json::json!(false),
        "the change must persist: {updated}"
    );

    drop(database);
    let _ = std::fs::remove_file(&path);
}
