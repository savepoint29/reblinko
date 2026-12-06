use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::{config::AppConfig, postgres::Database};
use tower::ServiceExt;
use uuid::Uuid;
async fn rejects_missing_namespace(path: &str) {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("malformed-transfer-{}", Uuid::new_v4()))
            .fetch_one(db.pool())
            .await
            .unwrap();
    let root = std::env::temp_dir().join(format!("malformed-transfer-{}", Uuid::new_v4()));
    let app: Router =
        blinko_native::operations::router_with_root(db.pool().clone(), root).layer(Extension(
            RequestContext::authenticated(Uuid::nil(), owner.into(), "user"),
        ));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"format":"blinko-notes-v2","version":2,"notes":[]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn missing_v2_namespace_returns_400_in_preflight() {
    rejects_missing_namespace("/api/v2/transfers/preflight?format=json").await;
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn missing_v2_namespace_returns_400_in_legacy_import() {
    rejects_missing_namespace("/api/v2/operations/import").await;
}
