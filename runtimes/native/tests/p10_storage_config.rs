use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::{config::AppConfig, postgres::Database};
use blinko_native::storage_config;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;
async fn call(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}
#[tokio::test]
async fn requires_admin_before_database_or_network_access() {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgresql://unused@127.0.0.1:1/unused")
        .unwrap();
    for (ctx, status) in [
        (
            RequestContext::anonymous(Uuid::nil()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            RequestContext::authenticated(Uuid::nil(), 1, "user"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let app: Router = storage_config::router(pool.clone()).layer(Extension(ctx));
        for (method, path) in [
            ("GET", "/api/v2/storage/config"),
            ("GET", "/api/v2/storage/templates"),
            ("GET", "/api/v2/storage/management"),
            (
                "POST",
                "/api/v2/storage/probes/00000000-0000-0000-0000-000000000000/cleanup",
            ),
            ("PUT", "/api/v2/storage/config"),
            ("PUT", "/api/v2/storage/default"),
            ("POST", "/api/v2/storage/test/legacy"),
        ] {
            assert_eq!(call(&app, method, path, json!({})).await.0, status);
        }
    }
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL database"]
async fn write_only_credentials_rotation_and_immutable_profile_destination() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let app: Router = storage_config::router(database.pool().clone()).layer(Extension(
        RequestContext::authenticated(Uuid::nil(), 1, "superadmin"),
    ));
    let mut config = json!({"id":"legacy","endpoint":"http://127.0.0.1:9000","bucket":"blinko-p10-contract","region":"us-east-1","access_key_id":"PRIVATE-ID","secret_access_key":"PRIVATE-KEY","upload_prefix":"old","r2":false});
    let (status, safe) = call(&app, "PUT", "/api/v2/storage/config", config.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!safe.to_string().contains("PRIVATE"));
    config["secret_access_key"] = json!("ROTATED-SECRET");
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", config.clone())
            .await
            .0,
        StatusCode::OK
    );
    config.as_object_mut().unwrap().remove("secret_access_key");
    config.as_object_mut().unwrap().remove("access_key_id");
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", config.clone())
            .await
            .0,
        StatusCode::OK
    );
    let (_, safe) = call(&app, "GET", "/api/v2/storage/config", json!({})).await;
    assert!(!safe.to_string().contains("SECRET"));
    assert!(!safe.to_string().contains("PRIVATE"));
    assert_eq!(safe["profiles"][0]["has_credentials"], true);
    config["bucket"] = json!("another-bucket");
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", config).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/api/v2/storage/default",
            json!({"default_profile":"missing"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/api/v2/storage/default",
            json!({"default_profile":"legacy"})
        )
        .await
        .0,
        StatusCode::OK
    );
    // A corrupt/manual JSON edit must not silently rebind historical resources.
    sqlx::query("UPDATE storage_profiles SET config=jsonb_set(config,'{bucket}','\"changed-behind-identity\"') WHERE id='legacy'")
        .execute(database.pool()).await.unwrap();
    assert!(
        blinko_infra::storage::load_profiles(database.pool())
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and loopback MinIO"]
async fn saved_storage_changes_apply_to_existing_services_without_restart() {
    use axum::body::Bytes;
    use blinko_core::{
        application::attachments::AttachmentService, domain::attachment::AttachmentUpload,
        ports::storage::ObjectStorage,
    };
    use blinko_infra::{attachments::PostgresAttachmentRepository, storage::configured_storage};
    use futures_util::{StreamExt, stream};
    use std::sync::Arc;
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let owner: i32 = sqlx::query_scalar(
        "INSERT INTO accounts(name,role) VALUES('live-storage-owner','superadmin') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let root = std::env::temp_dir().join(format!("p10-live-{}", Uuid::new_v4()));
    let storage = configured_storage(pool, root.to_str().unwrap(), 104857600)
        .await
        .unwrap();
    // Independent long-lived handle, as in a separately running worker.
    let worker_storage = configured_storage(pool, root.to_str().unwrap(), 104857600)
        .await
        .unwrap();
    let mut registry = blinko_infra::worker::JobHandlerRegistry::new();
    blinko_infra::attachment_jobs::register_attachment_job_handlers(
        &mut registry,
        pool.clone(),
        worker_storage.clone(),
    )
    .unwrap();
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(pool.clone())),
        storage.clone(),
    );
    let app: Router = storage_config::router(pool.clone()).layer(Extension(
        RequestContext::authenticated(Uuid::nil(), owner.into(), "superadmin"),
    ));
    let request = AttachmentUpload {
        name: "hot.png".into(),
        attachment_type: "image/png".into(),
        note_id: None,
        expected_size: Some(3),
        metadata: None,
    };
    let local = service
        .upload(
            owner.into(),
            &request,
            Box::pin(stream::iter([Ok(Bytes::from_static(b"old"))])),
        )
        .await
        .unwrap();
    assert!(local.path.starts_with("/api/file/"));
    let prefix = format!("live-{}", Uuid::new_v4());
    let mut profile = json!({"id":"live","endpoint":"http://127.0.0.1:9000","bucket":"blinko-p10-contract","region":"us-east-1","access_key_id":"minioadmin","secret_access_key":"minioadmin","upload_prefix":prefix,"r2":false});
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", profile.clone())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/api/v2/storage/default",
            json!({"default_profile":"live"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let remote = service
        .upload(
            owner.into(),
            &request,
            Box::pin(stream::iter([Ok(Bytes::from_static(b"new"))])),
        )
        .await
        .unwrap();
    assert!(
        remote
            .path
            .starts_with(&format!("/api/storage/live/{prefix}/")),
        "saved default must apply without rebuilding service: {}",
        remote.path
    );
    let key = worker_storage.key_for_path(&remote.path).unwrap();
    assert_eq!(
        worker_storage
            .get(&key)
            .await
            .unwrap()
            .body
            .next()
            .await
            .unwrap()
            .unwrap(),
        b"new".as_slice()
    );
    assert_eq!(
        service
            .content(owner.into(), local.id)
            .await
            .unwrap()
            .1
            .body
            .next()
            .await
            .unwrap()
            .unwrap(),
        b"old".as_slice()
    );
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    let pending_service = service.clone();
    let pending_request = request.clone();
    let pending = tokio::spawn(async move {
        pending_service
            .upload(
                owner.into(),
                &pending_request,
                Box::pin(stream::once(async move {
                    started_tx.send(()).unwrap();
                    resume_rx.await.unwrap();
                    Ok(Bytes::from_static(b"run"))
                })),
            )
            .await
            .unwrap()
    });
    started_rx.await.unwrap();
    assert_eq!(
        call(
            &app,
            "PUT",
            "/api/v2/storage/default",
            json!({"default_profile":null})
        )
        .await
        .0,
        StatusCode::OK
    );
    profile["upload_prefix"] = json!(format!("{prefix}-next"));
    profile["secret_access_key"] = json!("invalid-test-only-secret");
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", profile.clone())
            .await
            .0,
        StatusCode::OK
    );
    assert!(worker_storage.metadata(&key).await.is_err());
    resume_tx.send(()).unwrap();
    let finished = pending.await.unwrap();
    assert!(
        finished
            .path
            .starts_with(&format!("/api/storage/live/{prefix}/"))
    );
    profile["secret_access_key"] = json!("minioadmin");
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", profile.clone())
            .await
            .0,
        StatusCode::OK
    );
    let new_local = service
        .upload(
            owner.into(),
            &request,
            Box::pin(stream::iter([Ok(Bytes::from_static(b"loc"))])),
        )
        .await
        .unwrap();
    assert!(new_local.path.starts_with("/api/file/"));
    assert_eq!(
        call(
            &app,
            "PUT",
            "/api/v2/storage/default",
            json!({"default_profile":"live"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let next = service
        .upload(
            owner.into(),
            &request,
            Box::pin(stream::iter([Ok(Bytes::from_static(b"pre"))])),
        )
        .await
        .unwrap();
    assert!(
        next.path
            .starts_with(&format!("/api/storage/live/{prefix}-next/"))
    );
    // Invalid new credentials must be used by existing handles, never silently
    // fall back to cached credentials or the local upload destination.
    profile["secret_access_key"] = json!("invalid-test-only-secret");
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", profile.clone())
            .await
            .0,
        StatusCode::OK
    );
    assert!(worker_storage.metadata(&key).await.is_err());
    profile["secret_access_key"] = json!("minioadmin");
    assert_eq!(
        call(&app, "PUT", "/api/v2/storage/config", profile).await.0,
        StatusCode::OK
    );
    assert_eq!(worker_storage.metadata(&key).await.unwrap().size, 3);
    let (_, config) = call(&app, "GET", "/api/v2/storage/config", json!({})).await;
    assert_eq!(config["restart_required"], false);
    service.delete(owner.into(), remote.id).await.unwrap();
    assert!(matches!(
        blinko_infra::worker::worker_tick(
            pool,
            &registry,
            blinko_infra::worker::WorkerConfig::default()
        )
        .await
        .unwrap(),
        blinko_infra::worker::WorkerTick::Succeeded(_)
    ));
    assert!(!worker_storage.exists(&key).await.unwrap());
    for attachment in [finished, next] {
        let key = worker_storage.key_for_path(&attachment.path).unwrap();
        assert!(worker_storage.delete(&key).await.unwrap());
    }
    std::fs::remove_dir_all(root).unwrap();
}
