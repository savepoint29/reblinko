use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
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
use serde_json::{Value, json};
use tower::ServiceExt;

const ENCODED: &str = "pbkdf2:00112233445566778899aabbccddeeff:88a81166e02b4a9bb3c1b0c9b79a0a54451137629aad9356f4ce96660d1d4aa5713aa2edf657ca99267c91be9345949f6aa35176c50e50d74ca28909b5b1cd2c";

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn resources_native_bytes_auth_owner_markers_move_and_rename() {
    resources_contract(false).await;
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL; S3 protocol transport has separate MinIO acceptance"]
async fn p10_remote_native_and_legacy_owner_bytes_are_admitted_before_storage() {
    resources_contract(true).await;
}
async fn resources_contract(remote: bool) {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let owner_name = if remote {
        "remote-owner"
    } else {
        "resource-owner"
    };
    let other_name = if remote {
        "remote-other"
    } else {
        "resource-other"
    };
    for name in [owner_name, other_name] {
        sqlx::query("INSERT INTO accounts(name,password,role)VALUES($1,$2,'user')")
            .bind(name)
            .bind(ENCODED)
            .execute(database.pool())
            .await
            .unwrap();
    }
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
    let _cleanup = FixtureDirectory(storage_root.clone());
    use blinko_core::ports::storage::ObjectStorage;
    let remote_store = Arc::new(blinko_infra::storage::S3Storage::from_store(
        Arc::new(object_store::memory::InMemory::new()),
        8 * 1024 * 1024,
    ));
    let storage: Arc<dyn ObjectStorage> = if remote {
        Arc::new(
            blinko_infra::storage::StorageRouter::new(
                Arc::new(LocalStorage::new(&storage_root, 8 * 1024 * 1024)),
                std::collections::BTreeMap::from([
                    ("p10".into(), remote_store.clone()),
                    ("legacy".into(), remote_store),
                ]),
                Some("p10".into()),
                "old-prefix".into(),
            )
            .unwrap(),
        )
    } else {
        Arc::new(LocalStorage::new(&storage_root, 8 * 1024 * 1024))
    };
    let attachments = Arc::new(AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(database.pool().clone())),
        storage.clone(),
    ));
    if remote {
        let owner_id: i64 = sqlx::query_scalar::<_, i32>("SELECT id FROM accounts WHERE name=$1")
            .bind(owner_name)
            .fetch_one(database.pool())
            .await
            .unwrap()
            .into();
        let (_, parent) = attachments
            .create_folder(owner_id, "parent", None)
            .await
            .unwrap();
        assert_eq!(parent, "old-prefix,parent");
        let (_, child) = attachments
            .create_folder(owner_id, "child", Some("old-prefix/parent"))
            .await
            .unwrap();
        assert_eq!(child, "old-prefix,parent,child");
        assert!(
            storage
                .exists(
                    &storage
                        .key_for_path("/api/storage/p10/old-prefix/parent/child/.folder")
                        .unwrap()
                )
                .await
                .unwrap()
        );
    }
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
        AppServices::new(auth, attachments, comments, notes, references, shares, tags),
        setup,
    ));

    let owner = login(&app, owner_name).await;
    let other = login(&app, other_name).await;
    let bytes = "中文真实附件\0bytes".as_bytes();
    let upload = call(
        &app,
        "POST",
        "/api/v2/resources?name=%E8%B5%84%E6%96%99.txt&type=text%2Fplain",
        Some(&owner),
        bytes,
    )
    .await;
    assert_eq!(upload.0, StatusCode::CREATED);
    let owned: Value = serde_json::from_slice(&upload.1).unwrap();
    let id = owned["id"].as_i64().unwrap();
    let stable = format!("/api/v2/resources/{id}/content");
    assert_eq!(
        call(&app, "GET", &stable, None, b"").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", &stable, Some(&other), b"").await.0,
        StatusCode::NOT_FOUND
    );
    for (range, status, expected) in [
        ("bytes=1-3", StatusCode::PARTIAL_CONTENT, "bytes 1-3/"),
        (
            "bytes=99999-",
            StatusCode::RANGE_NOT_SATISFIABLE,
            "bytes */",
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&stable)
                    .header("authorization", format!("Bearer {owner}"))
                    .header("range", range)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()["content-range"],
            format!("{expected}{}", bytes.len())
        );
        if status == StatusCode::PARTIAL_CONTENT {
            assert_eq!(response.headers()["cache-control"], "private, no-cache");
            assert_eq!(
                response.into_body().collect().await.unwrap().to_bytes(),
                &bytes[1..=3]
            );
        }
    }
    let original = owned["path"].as_str().unwrap().to_owned();
    let foreign = call(
        &app,
        "POST",
        "/api/v2/resources?name=foreign.txt",
        Some(&other),
        b"private",
    )
    .await;
    assert_eq!(foreign.0, StatusCode::CREATED);
    let foreign: Value = serde_json::from_slice(&foreign.1).unwrap();
    let foreign_id = foreign["id"].as_i64().unwrap();
    let path = format!("/api/v2/resources/content?path={}", encode(&original));
    assert_eq!(
        call(&app, "GET", &path, None, b"").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", &path, Some(&other), b"").await.0,
        StatusCode::NOT_FOUND
    );
    // Cached private bytes must be reauthorized even with a matching validator.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&path)
                .header("authorization", format!("Bearer {owner}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "private, no-cache");
    assert_eq!(response.headers()["vary"], "Authorization");
    let filename = owned["name"]
        .as_str()
        .unwrap()
        .bytes()
        .map(|b| format!("%{b:02X}"))
        .collect::<String>();
    assert_eq!(
        response.headers()["content-disposition"],
        format!("inline; filename*=UTF-8''{filename}")
    );
    let etag = response.headers()["etag"].clone();
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        bytes
    );
    for (token, status) in [
        (Some(&owner), StatusCode::NOT_MODIFIED),
        (Some(&other), StatusCode::NOT_FOUND),
        (None, StatusCode::UNAUTHORIZED),
    ] {
        let mut request = Request::builder().uri(&path).header("if-none-match", &etag);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == StatusCode::NOT_MODIFIED {
            assert_eq!(response.headers()["cache-control"], "private, no-cache");
            assert_eq!(response.headers()["vary"], "Authorization");
            assert_eq!(response.headers()["etag"], etag);
            assert!(
                response
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                    .is_empty()
            );
        } else {
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
    }
    assert_eq!(call(&app, "GET", &path, Some(&owner), b"").await.1, bytes);
    if remote {
        let capture = original.strip_prefix("/api/storage/p10/").unwrap();
        let remote_url = format!("/api/storage/p10/{}", encode(capture));
        assert_eq!(
            call(&app, "GET", &remote_url, None, b"").await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&app, "GET", &remote_url, Some(&other), b"").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "GET", &remote_url, Some(&owner), b"").await.1,
            bytes
        );
        let legacy_path = "/api/s3file/old-prefix/中文%20#图.txt";
        storage
            .put(
                &storage.key_for_path(legacy_path).unwrap(),
                Box::pin(futures_util::stream::iter([Ok(
                    axum::body::Bytes::copy_from_slice(bytes),
                )])),
                blinko_core::ports::storage::StoragePutOptions::default(),
            )
            .await
            .unwrap();
        sqlx::query("UPDATE attachments SET path=$1 WHERE id=$2")
            .bind(legacy_path)
            .bind(id as i32)
            .execute(database.pool())
            .await
            .unwrap();
        let legacy_url = format!("/api/s3file/{}", encode("old-prefix/中文%20#图.txt"));
        assert_eq!(
            call(&app, "GET", &legacy_url, None, b"").await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&app, "GET", &legacy_url, Some(&other), b"").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "GET", &legacy_url, Some(&owner), b"").await.1,
            bytes
        );
        sqlx::query("UPDATE attachments SET path=$1 WHERE id=$2")
            .bind(&original)
            .bind(id as i32)
            .execute(database.pool())
            .await
            .unwrap();
    }
    let folder = json_call(
        &app,
        "POST",
        "/api/v2/resources/folders",
        &owner,
        json!({"name":"folder","parent":"nested"}),
    )
    .await;
    assert_eq!(folder.0, StatusCode::OK);
    assert_eq!(folder.1["name"], "folder");
    assert_eq!(folder.1["path"], "nested,folder");
    let marker_path = if remote {
        "/api/storage/p10/nested/folder/.folder"
    } else {
        "/api/file/nested/folder/.folder"
    };
    assert!(
        storage
            .exists(&storage.key_for_path(marker_path).unwrap())
            .await
            .unwrap()
    );
    // ALL requested IDs must pass ownership preflight before the first journal move.
    for ids in [vec![id, foreign_id], vec![id, 2147483647]] {
        let denied = json_call(
            &app,
            "POST",
            "/api/v2/resources/move",
            &owner,
            json!({"ids":ids,"target_folder":"nested,folder"}),
        )
        .await;
        assert_eq!(denied.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&app, "GET", &path, Some(&owner), b"").await.1, bytes);
        let current: String = sqlx::query_scalar("SELECT path FROM attachments WHERE id=$1")
            .bind(id as i32)
            .fetch_one(database.pool())
            .await
            .unwrap();
        assert_eq!(current, original);
        let journals: i64 =
            sqlx::query_scalar("SELECT count(*) FROM file_operations WHERE attachment_id=$1")
                .bind(id as i32)
                .fetch_one(database.pool())
                .await
                .unwrap();
        assert_eq!(
            journals, 0,
            "denied batches must not create relocation journals"
        );
    }
    let moved = json_call(
        &app,
        "POST",
        "/api/v2/resources/move",
        &owner,
        json!({"ids":[id,id],"target_folder":"nested,folder"}),
    )
    .await;
    assert_eq!(moved.0, StatusCode::OK);
    let renamed = json_call(
        &app,
        "PUT",
        &format!("/api/v2/resources/{id}/name"),
        &owner,
        json!({"name":"重命名.txt"}),
    )
    .await;
    assert_eq!(renamed.0, StatusCode::OK);
    let renamed_path = renamed.1["path"].as_str().unwrap();
    assert!(renamed_path.contains("nested/folder/重命名.txt"));
    let new_url = format!("/api/v2/resources/content?path={}", encode(renamed_path));
    assert_eq!(
        call(&app, "GET", &new_url, Some(&owner), b"").await.1,
        bytes
    );
    assert_eq!(
        call(&app, "GET", &new_url, Some(&other), b"").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(call(&app, "GET", &path, Some(&owner), b"").await.1, bytes);
    assert_eq!(
        json_call(
            &app,
            "PUT",
            &format!("/api/v2/resources/{foreign_id}/name"),
            &owner,
            json!({"name":"stolen.txt"})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM file_operations WHERE state<>'completed'")
            .fetch_one(database.pool())
            .await
            .unwrap();
    assert_eq!(pending, 0);
    if storage_root.exists() {
        tokio::fs::remove_dir_all(storage_root).await.unwrap();
    }
}
fn encode(s: &str) -> String {
    s.bytes().map(|b| format!("%{b:02X}")).collect()
}
async fn login(app: &axum::Router, name: &str) -> String {
    let r = call(
        app,
        "POST",
        "/api/auth/login",
        None,
        json!({"username":name,"password":"blinko-rust-p0"})
            .to_string()
            .as_bytes(),
    )
    .await;
    assert_eq!(r.0, StatusCode::OK);
    serde_json::from_slice::<Value>(&r.1).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}
async fn json_call(
    app: &axum::Router,
    method: &str,
    path: &str,
    token: &str,
    value: Value,
) -> (StatusCode, Value) {
    let r = call(app, method, path, Some(token), value.to_string().as_bytes()).await;
    (r.0, serde_json::from_slice(&r.1).unwrap())
}
async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &[u8],
) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let r = app
        .clone()
        .oneshot(req.body(Body::from(body.to_vec())).unwrap())
        .await
        .unwrap();
    let status = r.status();
    (
        status,
        r.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
}

struct FixtureDirectory(std::path::PathBuf);
impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
