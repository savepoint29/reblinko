use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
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
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn public_native_resources_stream_real_bytes_and_reject_revoked_access() {
    public_bytes_contract(None).await;
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn p10_remote_public_tickets_password_view_limit_and_revocation() {
    public_bytes_contract(Some("/api/storage/p10/")).await;
    public_bytes_contract(Some("/api/s3file/")).await;
}
async fn public_bytes_contract(remote: Option<&str>) {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let account_id:i32=sqlx::query_scalar(r#"INSERT INTO "accounts" ("name","nickname","role","updatedAt") VALUES ('p95-bytes-' || gen_random_uuid()::text,'p95-bytes','user',now()) RETURNING "id""#).fetch_one(database.pool()).await.unwrap();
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
    use blinko_core::ports::storage::{ObjectStorage, StoragePutOptions};
    let store = Arc::new(blinko_infra::storage::S3Storage::from_store(
        Arc::new(object_store::memory::InMemory::new()),
        8 * 1024 * 1024,
    ));
    let storage: Arc<dyn ObjectStorage> = if remote.is_some() {
        Arc::new(
            blinko_infra::storage::StorageRouter::new(
                Arc::new(LocalStorage::new(&storage_root, 8 * 1024 * 1024)),
                std::collections::BTreeMap::from([
                    ("p10".into(), store.clone()),
                    ("legacy".into(), store),
                ]),
                Some("p10".into()),
                String::new(),
            )
            .unwrap(),
        )
    } else {
        Arc::new(LocalStorage::new(&storage_root, 8 * 1024 * 1024))
    };
    let resource_path = format!("{}uploads/中文%20#字面.bin", remote.unwrap_or("/api/file/"));
    storage
        .put(
            &storage.key_for_path(&resource_path).unwrap(),
            Box::pin(futures_util::stream::iter([Ok(
                axum::body::Bytes::from_static(b"real public bytes"),
            )])),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    let attachments = Arc::new(AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(database.pool().clone())),
        storage,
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
            shares.clone(),
            tags,
        ),
        setup,
    ));

    let note = notes
        .create(
            account_id.into(),
            &blinko_core::domain::note::NewNote {
                content: "public body".into(),
                metadata: Some(json!({"secret":"private sentinel"})),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let shared = shares
        .share_note(
            account_id.into(),
            note.id,
            &blinko_core::domain::share::ShareNoteRequest {
                password: Some("123456".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let resource:i32=sqlx::query_scalar(r#"INSERT INTO "attachments" ("name","path","size","type","noteId","accountId","storageState","updatedAt") VALUES ('中文.bin',$3,17,'application/octet-stream',$1,$2,'ready',now()) RETURNING "id""#).bind(note.id as i32).bind(account_id).bind(&resource_path).fetch_one(database.pool()).await.unwrap();
    let uri = format!("/api/v2/public-shares/resources/{resource}/content");
    let legacy = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(
                    resource_path
                        .bytes()
                        .map(|b| {
                            if b == b'/' {
                                "/".into()
                            } else {
                                format!("%{b:02X}")
                            }
                        })
                        .collect::<String>(),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        !legacy.status().is_success(),
        "legacy raw file URL must not bypass protected native shares"
    );

    let key = shared.share_encrypted_url.unwrap();
    async fn request(
        app: &axum::Router,
        uri: &str,
        key: &str,
        password: Option<&str>,
        ticket: Option<&str>,
    ) -> axum::response::Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"share_key":key,"password":password,"ticket":ticket}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    }
    assert_eq!(
        request(&app, &uri, &key, None, None).await.status(),
        StatusCode::NOT_FOUND
    );
    sqlx::query(r#"UPDATE "notes" SET "shareMaxView"=1,"shareViewCount"=0 WHERE "id"=$1"#)
        .bind(note.id as i32)
        .execute(database.pool())
        .await
        .unwrap();
    let admitted = request(
        &app,
        "/api/v2/public-shares/detail",
        &key,
        Some("123456"),
        None,
    )
    .await;
    assert_eq!(admitted.status(), StatusCode::OK);
    let admitted: serde_json::Value =
        serde_json::from_slice(&admitted.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let ticket = admitted["ticket"].as_str().unwrap().to_owned();
    assert_eq!(
        request(
            &app,
            "/api/v2/public-shares/detail",
            &key,
            Some("123456"),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, &uri, "another-share-key", None, Some(&ticket))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let private = notes
        .create(
            account_id.into(),
            &blinko_core::domain::note::NewNote {
                content: "private resource note".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let private_resource:i32=sqlx::query_scalar(r#"INSERT INTO "attachments" ("name","path","size","type","noteId","accountId","storageState","updatedAt") VALUES ('private.bin',$3,17,'application/octet-stream',$1,$2,'ready',now()) RETURNING "id""#).bind(private.id as i32).bind(account_id).bind(&resource_path).fetch_one(database.pool()).await.unwrap();
    assert_eq!(
        request(
            &app,
            &format!("/api/v2/public-shares/resources/{private_resource}/content"),
            &key,
            None,
            Some(&ticket)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let response = request(&app, &uri, &key, None, Some(&ticket)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"real public bytes"
    );
    let response = request(
        &app,
        "/api/v2/public-shares/detail",
        &key,
        None,
        Some(&ticket),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!text.contains("private sentinel"));
    assert!(!text.contains("share_password"));
    let count: i32 = sqlx::query_scalar(r#"SELECT "shareViewCount" FROM "notes" WHERE "id"=$1"#)
        .bind(note.id as i32)
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(
        count, 1,
        "resource and ticket detail retry must not increment page views"
    );

    shares
        .share_note(
            account_id.into(),
            note.id,
            &blinko_core::domain::share::ShareNoteRequest {
                is_cancel: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        request(&app, &uri, &key, None, Some(&ticket))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    if storage_root.exists() {
        std::fs::remove_dir_all(storage_root).unwrap();
    }
}
