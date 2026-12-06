use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::{
    config::AppConfig,
    operations::backup::BackupConfig,
    postgres::Database,
    worker::{JobHandlerRegistry, WorkerConfig, worker_tick},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;
async fn request(app: &Router, path: &str, body: impl AsRef<[u8]>) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.as_ref().to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn native_json_preview_confirm_status_and_private_download() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 = sqlx::query_scalar(
        "INSERT INTO accounts(name,role) VALUES('native-transfer','user') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let root = std::env::temp_dir().join(format!("native-transfer-{}", Uuid::new_v4()));
    let app: Router =
        blinko_native::operations::router_with_root(pool.clone(), root.clone()).layer(Extension(
            RequestContext::authenticated(Uuid::nil(), owner.into(), "user"),
        ));
    let anon: Router = blinko_native::operations::router_with_root(pool.clone(), root.clone())
        .layer(Extension(RequestContext::anonymous(Uuid::nil())));
    let foreign: Router =
        blinko_native::operations::router_with_root(pool.clone(), root.clone()).layer(Extension(
            RequestContext::authenticated(Uuid::nil(), 0, "user"),
        ));
    let input = json!({"format":"blinko-notes-v2","version":2,"source_namespace":"api-fixture","notes":[{"source_id":"one","content":"API transfer","type":0,"created_at":"2012-01-01T01:01:01.123+08:00","updated_at":"2013-01-01T00:00:00Z"}]});
    let input = serde_json::to_string(&input).unwrap();
    for path in [
        "/api/v2/transfers/preflight?format=json",
        "/api/v2/transfers/export",
        "/api/v2/transfers/00000000-0000-0000-0000-000000000000/import",
    ] {
        assert_eq!(
            request(
                &anon,
                path,
                if path.ends_with("export") {
                    r#"{"format":"json"}"#
                } else {
                    &input
                }
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        request(&app, "/api/v2/transfers/preflight?format=json", "{")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &app,
            "/api/v2/transfers/preflight?format=json",
            vec![b' '; 8 * 1024 * 1024 + 1]
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &app,
            "/api/v2/transfers/preflight?format=bko",
            input.as_str()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, preview) = request(
        &app,
        "/api/v2/transfers/preflight?format=json&filename=notes.json",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["new_count"], 1);
    let path = format!(
        "/api/v2/transfers/{}/import",
        preview["preview_id"].as_str().unwrap()
    );
    assert_eq!(request(&foreign, &path, "").await.0, StatusCode::NOT_FOUND);
    let (status, operation) = request(&app, &path, "").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(request(&app, &path, "").await.1["id"], operation["id"]);
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: root.join("files"),
        },
    )
    .unwrap();
    let registry = Arc::new(registry);
    worker_tick(pool, &registry, WorkerConfig::default())
        .await
        .unwrap();
    let op_id = operation["id"].as_str().unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v2/operations/{op_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status["state"], "succeeded");
    assert_eq!(status["artifact"]["new_count"], 1);
    let (status, export) = request(&app, "/api/v2/transfers/export", r#"{"format":"json"}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    worker_tick(pool, &registry, WorkerConfig::default())
        .await
        .unwrap();
    let path = format!(
        "/api/v2/operations/{}/download",
        export["id"].as_str().unwrap()
    );
    let response = app
        .clone()
        .oneshot(Request::builder().uri(&path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let value: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(value["format"], "blinko-notes-v2");
    let response = foreign
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (status, preview) = request(
        &app,
        "/api/v2/transfers/preflight?format=json",
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["duplicate_count"], 1);
    // Compatibility: old import reads both v2 and v1; old export still emits v1.
    assert_eq!(
        request(&app, "/api/v2/operations/import", input).await.0,
        StatusCode::ACCEPTED
    );
    worker_tick(pool, &registry, WorkerConfig::default())
        .await
        .unwrap();
    assert_eq!(
        request(
            &app,
            "/api/v2/operations/import",
            r#"{"format":"blinko-notes-v1","notes":[{"content":"old client","type":-1}]}"#
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    worker_tick(pool, &registry, WorkerConfig::default())
        .await
        .unwrap();
    let (status, export) = request(&app, "/api/v2/operations/export", "").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    worker_tick(pool, &registry, WorkerConfig::default())
        .await
        .unwrap();
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v2/operations/{}/download",
                    export["id"].as_str().unwrap()
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let value: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(value["format"], "blinko-notes-v1");
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn native_markdown_zip_preview_worker_and_download_formats() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("native-archive-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("native-archive-{}", Uuid::new_v4()));
    let app: Router =
        blinko_native::operations::router_with_root(pool.clone(), root.clone()).layer(Extension(
            RequestContext::authenticated(Uuid::nil(), owner.into(), "user"),
        ));
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: root.join("files"),
        },
    )
    .unwrap();
    let registry = Arc::new(registry);
    for (format, raw) in [("markdown", vec![255]), ("zip", b"not a ZIP".to_vec())] {
        assert_eq!(
            request(
                &app,
                &format!("/api/v2/transfers/preflight?format={format}"),
                raw
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        request(&app, "/api/v2/transfers/export", r#"{"format":"markdown"}"#)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let md=b"---\nsource_namespace: native-markdown\nsource_id: one\ncreated_at: 2020-01-02T03:04:05.123456+08:00\nupdated_at: 2021-02-03T04:05:06.789123Z\ncustom: preserved\n---\nNative Markdown";
    let (status, preview) = request(
        &app,
        "/api/v2/transfers/preflight?format=markdown&filename=one.md",
        md,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["new_count"], 1);
    assert!(
        preview["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap().contains("Unknown front matter"))
    );
    let (status, operation) = request(
        &app,
        &format!(
            "/api/v2/transfers/{}/import",
            preview["preview_id"].as_str().unwrap()
        ),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    worker_tick(pool, &registry, WorkerConfig::default())
        .await
        .unwrap();
    let note: i32 = sqlx::query_scalar("SELECT id FROM notes WHERE \"accountId\"=$1")
        .bind(owner)
        .fetch_one(pool)
        .await
        .unwrap();
    for (format, extension) in [("markdown", "md"), ("zip", "zip")] {
        let (status, operation) = request(
            &app,
            "/api/v2/transfers/export",
            serde_json::to_vec(&json!({"format":format,"note_ids":[note]})).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        worker_tick(pool, &registry, WorkerConfig::default())
            .await
            .unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v2/operations/{}/download",
                        operation["id"].as_str().unwrap()
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()["content-disposition"]
                .to_str()
                .unwrap()
                .ends_with(&format!(".{extension}\""))
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let (status, preview) = request(
            &app,
            &format!("/api/v2/transfers/preflight?format={format}"),
            bytes,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(preview["duplicate_count"], 1);
    }
    assert!(operation["id"].is_string());
    std::fs::remove_dir_all(root).unwrap();
}
