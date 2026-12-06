//! The operations surface on the embedded engine, end to end.
//!
//! What this pins is the part that only exists when the pieces are wired together:
//! a superadmin asks for a backup, the embedded worker runs `VACUUM INTO`, the
//! result is published under the operation id, and the download route returns a
//! file that is actually a SQLite database. Each of those has a unit test; only this
//! one proves they are the same artifact directory and the same router state.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::sqlite::{
    database::SqliteDatabase,
    operations as sqlite_operations,
    queue::{SqliteJobQueue, SqliteWriteBarrier},
};
use blinko_infra::worker::{DrainBudget, JobHandlerRegistry, WorkerConfig, drain_once};
use blinko_native::operations;
use http_body_util::BodyExt;
use tower::ServiceExt;

const OWNER: i64 = 1;

struct Fixture {
    app: Router,
    database: SqliteDatabase,
    root: std::path::PathBuf,
    database_path: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    let directory = std::env::temp_dir().join(format!("blinko-ops-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let database_path = directory.join("source.db");
    let database = SqliteDatabase::open(database_path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    sqlx::query::<sqlx::Sqlite>(
        r#"INSERT INTO "accounts"("id","name","password") VALUES(?,'owner','x')"#,
    )
    .bind(OWNER)
    .execute(database.pool())
    .await
    .expect("account");
    sqlx::query::<sqlx::Sqlite>(r#"INSERT INTO "notes"("content","accountId") VALUES('kept',1)"#)
        .execute(database.pool())
        .await
        .expect("note");

    // The handler and the router must agree on the artifact directory; both derive it
    // from the same value here, exactly as `main` derives it from `BLINKO_STORAGE_ROOT`.
    let root = directory.join("operations");
    let app = operations::embedded_router_with_root(database.pool().clone(), root.clone()).layer(
        axum::Extension(RequestContext::authenticated(
            uuid::Uuid::nil(),
            OWNER,
            "superadmin",
        )),
    );
    Fixture {
        app,
        database,
        root,
        database_path,
    }
}

async fn call(app: &Router, method: &str, uri: &str) -> (StatusCode, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("responds");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec();
    (status, bytes)
}

#[tokio::test]
async fn a_backup_request_becomes_a_downloadable_database() {
    let fixture = fixture().await;

    let (status, body) = call(&fixture.app, "POST", "/api/v2/operations/backup").await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let operation: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(operation["kind"], serde_json::json!("backup.create"));
    assert_eq!(operation["state"], serde_json::json!("pending"));
    let id = operation["id"].as_str().expect("id").to_owned();

    // The window is only opened by the worker, so a queued backup does not yet
    // report maintenance.
    let (status, body) = call(&fixture.app, "GET", "/api/v2/maintenance").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).expect("json")["active"],
        serde_json::json!(false)
    );

    let mut registry = JobHandlerRegistry::new();
    sqlite_operations::register(
        &mut registry,
        fixture.database.pool().clone(),
        fixture.root.clone(),
    )
    .await
    .expect("register");
    let report = drain_once(
        &SqliteJobQueue::new(fixture.database.pool().clone()),
        &SqliteWriteBarrier::new(),
        &registry,
        WorkerConfig::default(),
        DrainBudget::default(),
    )
    .await
    .expect("drain");
    assert_eq!(report.succeeded, 1, "the backup job must run");

    let (status, body) = call(&fixture.app, "GET", &format!("/api/v2/operations/{id}")).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let operation: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        operation["state"],
        serde_json::json!("succeeded"),
        "{operation}"
    );
    let name = operation["artifact"]["name"]
        .as_str()
        .expect("artifact name");
    assert!(name.starts_with(&id) && name.ends_with(".db"), "{name}");

    let (status, bytes) = call(
        &fixture.app,
        "GET",
        &format!("/api/v2/operations/{id}/download"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    // Not "the response was 200": the bytes have to be a database, or the download
    // route is serving something that only looks like a backup.
    assert_eq!(&bytes[..16], b"SQLite format 3\0");

    // Reading the artifact as a database is the only proof it holds the data.
    let restored = sqlx::SqlitePool::connect(&format!(
        "sqlite:{}?mode=ro",
        fixture.root.join(name).display()
    ))
    .await
    .expect("archive opens");
    let content: String =
        sqlx::query_scalar::<sqlx::Sqlite, String>(r#"SELECT "content" FROM "notes" LIMIT 1"#)
            .fetch_one(&restored)
            .await
            .expect("note in archive");
    assert_eq!(content, "kept");
    restored.close().await;

    // The window is released by the handler, not by the caller.
    let (status, body) = call(&fixture.app, "GET", "/api/v2/maintenance").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).expect("json")["active"],
        serde_json::json!(false)
    );

    drop(fixture.database);
    let _ = std::fs::remove_dir_all(fixture.database_path.parent().unwrap());
}

#[tokio::test]
async fn an_export_imports_back_as_a_duplicate_through_the_routes() {
    let fixture = fixture().await;
    let note_id: i64 =
        sqlx::query_scalar::<sqlx::Sqlite, i64>(r#"SELECT "id" FROM "notes" LIMIT 1"#)
            .fetch_one(fixture.database.pool())
            .await
            .expect("note id");

    // Export one note by id, which is what makes it a v2 document with an identity.
    let (status, body) = call_json(
        &fixture.app,
        "/api/v2/transfers/export",
        serde_json::json!({"format": "json", "note_ids": [note_id]}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let export_id = serde_json::from_slice::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    drain(&fixture).await;

    let (status, bytes) = call(
        &fixture.app,
        "GET",
        &format!("/api/v2/operations/{export_id}/download"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let document: serde_json::Value = serde_json::from_slice(&bytes).expect("export is JSON");
    assert_eq!(document["format"], serde_json::json!("blinko-notes-v2"));
    assert_eq!(document["notes"][0]["content"], serde_json::json!("kept"));

    // Feed it back in. The export registered this instance as the source, so the
    // import must recognise its own file instead of duplicating the note.
    let (status, body) = call_body(
        &fixture.app,
        "POST",
        "/api/v2/transfers/preflight?format=json",
        serde_json::to_vec(&document).expect("serialize"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let preview: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        preview["duplicate_count"],
        serde_json::json!(1),
        "{preview}"
    );
    assert_eq!(preview["new_count"], serde_json::json!(0), "{preview}");
    let preview_id = preview["preview_id"].as_str().expect("preview id");

    let (status, body) = call(
        &fixture.app,
        "POST",
        &format!("/api/v2/transfers/{preview_id}/import"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let import_id = serde_json::from_slice::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    drain(&fixture).await;

    let (status, body) = call(
        &fixture.app,
        "GET",
        &format!("/api/v2/operations/{import_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let operation: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        operation["state"],
        serde_json::json!("succeeded"),
        "{operation}"
    );
    assert_eq!(
        operation["artifact"]["duplicate_count"],
        serde_json::json!(1)
    );

    let count: i64 = sqlx::query_scalar::<sqlx::Sqlite, i64>(r#"SELECT count(*) FROM "notes""#)
        .fetch_one(fixture.database.pool())
        .await
        .expect("count");
    assert_eq!(count, 1, "a round trip must not duplicate the note");

    drop(fixture.database);
    let _ = std::fs::remove_dir_all(fixture.database_path.parent().unwrap());
}

#[tokio::test]
async fn a_zip_preflight_names_the_missing_storage_profile() {
    let fixture = fixture().await;
    let (status, body) = call_body(
        &fixture.app,
        "POST",
        "/api/v2/transfers/preflight?format=zip",
        b"PK".to_vec(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("storage profile"),
        "the answer must name what is missing, got {body}"
    );

    // A backup stays superadmin-only on this engine too: the window and the artifact
    // are not something an ordinary account may open.
    let ordinary = operations::embedded_router_with_root(
        fixture.database.pool().clone(),
        fixture.root.clone(),
    )
    .layer(axum::Extension(RequestContext::authenticated(
        uuid::Uuid::nil(),
        OWNER,
        "user",
    )));
    let (status, body) = call(&ordinary, "POST", "/api/v2/operations/backup").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&body)
    );

    drop(fixture.database);
    let _ = std::fs::remove_dir_all(fixture.database_path.parent().unwrap());
}

async fn call_body(app: &Router, method: &str, uri: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("responds");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec();
    (status, bytes)
}

async fn call_json(app: &Router, uri: &str, value: serde_json::Value) -> (StatusCode, Vec<u8>) {
    call_body(
        app,
        "POST",
        uri,
        serde_json::to_vec(&value).expect("serialize"),
    )
    .await
}

async fn drain(fixture: &Fixture) {
    let mut registry = JobHandlerRegistry::new();
    sqlite_operations::register(
        &mut registry,
        fixture.database.pool().clone(),
        fixture.root.clone(),
    )
    .await
    .expect("register");
    drain_once(
        &SqliteJobQueue::new(fixture.database.pool().clone()),
        &SqliteWriteBarrier::new(),
        &registry,
        WorkerConfig::default(),
        DrainBudget::default(),
    )
    .await
    .expect("drain");
}

#[tokio::test]
async fn cancelling_a_backup_is_refused_with_the_reason() {
    let fixture = fixture().await;
    let (status, body) = call(&fixture.app, "POST", "/api/v2/operations/backup").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = serde_json::from_slice::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_owned();

    let (status, body) = call(&fixture.app, "DELETE", &format!("/api/v2/operations/{id}")).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        String::from_utf8_lossy(&body).contains("maintenance window"),
        "{}",
        String::from_utf8_lossy(&body)
    );

    drop(fixture.database);
    let _ = std::fs::remove_dir_all(fixture.database_path.parent().unwrap());
}
