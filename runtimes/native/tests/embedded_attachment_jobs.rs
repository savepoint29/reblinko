//! Attachment object cleanup on the embedded engine, end to end.
//!
//! The enqueue side was already here and already broken by omission: deleting a note
//! writes `delete_pending` plus a job in one transaction, and nothing claimed the
//! kind, so every file stayed on disk while its row waited for a worker that would
//! never come. Asserting the handler exists is not enough - the payload has to reach
//! the file the row names, through the same storage adapter the upload used.
use std::sync::Arc;

use blinko_infra::sqlite::{database::SqliteDatabase, queue::SqliteJobQueue};
use blinko_infra::storage::LocalStorage;
use blinko_infra::worker::{DrainBudget, JobHandlerRegistry, WorkerConfig, drain_once};
use blinko_native::{DatabaseHandle, register_embedded_job_handlers};

const OWNER: i64 = 7;

struct Fixture {
    database: SqliteDatabase,
    directory: std::path::PathBuf,
    registry: JobHandlerRegistry,
}

async fn fixture() -> Fixture {
    let directory = std::env::temp_dir().join(format!("blinko-attach-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(directory.join("files")).expect("storage root");
    let database = SqliteDatabase::open(directory.join("blinko.db").to_string_lossy().as_ref())
        .await
        .expect("opens");
    let mut registry = JobHandlerRegistry::new();
    register_embedded_job_handlers(
        &mut registry,
        database.pool().clone(),
        directory.join("operations"),
        DatabaseHandle::Sqlite(database.pool().clone()),
        Arc::new(LocalStorage::new(directory.join("files"), 8 * 1024 * 1024)),
    )
    .await
    .expect("registers");
    Fixture {
        database,
        directory,
        registry,
    }
}

/// Writes the object at the path the attachment row will name, and the row itself.
async fn seed(fixture: &Fixture, path: &str, state: &str) -> i64 {
    let object = fixture
        .directory
        .join("files")
        .join("uploads")
        .join("a.txt");
    std::fs::create_dir_all(object.parent().expect("parent")).expect("uploads");
    std::fs::write(&object, b"attachment bytes").expect("writes the object");

    let id: i64 = sqlx::query_scalar::<sqlx::Sqlite, i64>(
        r#"INSERT INTO "attachments"("noteId","path","storageState","type","accountId","updatedAt")
           VALUES(NULL,?,?, 'file', ?, 0)
           RETURNING "id""#,
    )
    .bind(path)
    .bind(state)
    .bind(OWNER)
    .fetch_one(fixture.database.pool())
    .await
    .expect("attachment row");
    id
}

async fn enqueue(fixture: &Fixture, id: i64, path: &str, state: &str) -> i64 {
    sqlx::query::<sqlx::Sqlite>(r#"UPDATE "attachments" SET "storageState"=? WHERE "id"=?"#)
        .bind(state)
        .bind(id)
        .execute(fixture.database.pool())
        .await
        .expect("marks pending");
    let job = blinko_contract::jobs::attachment_object_delete_job(
        id,
        Some(OWNER),
        path,
        "note hard delete",
    );
    sqlx::query_scalar::<sqlx::Sqlite, i64>(
        r#"INSERT INTO "jobs"("kind","payload","payload_version","idempotency_key")
           VALUES(?1,?2,1,?3) RETURNING "id""#,
    )
    .bind(job.kind)
    .bind(job.payload.to_string())
    .bind(format!("note-delete:1:{id}"))
    .fetch_one(fixture.database.pool())
    .await
    .expect("enqueues")
}

async fn drain(fixture: &Fixture) -> blinko_infra::worker::DrainReport {
    let queue = Arc::new(SqliteJobQueue::new(fixture.database.pool().clone()));
    drain_once(
        queue.as_ref(),
        fixture.database.barrier().as_ref(),
        &fixture.registry,
        WorkerConfig::default(),
        DrainBudget::default(),
    )
    .await
    .expect("drains")
}

#[tokio::test]
async fn a_deleted_note_takes_its_file_and_its_row() {
    let fixture = fixture().await;
    let id = seed(&fixture, "/api/file/uploads/a.txt", "ready").await;
    enqueue(&fixture, id, "/api/file/uploads/a.txt", "delete_pending").await;

    let report = drain(&fixture).await;
    assert_eq!(report.succeeded, 1, "report: {report:?}");
    assert!(
        !fixture.directory.join("files/uploads/a.txt").exists(),
        "the object must be gone"
    );
    let rows: i64 =
        sqlx::query_scalar::<sqlx::Sqlite, i64>(r#"SELECT count(*) FROM "attachments""#)
            .fetch_one(fixture.database.pool())
            .await
            .expect("count");
    assert_eq!(rows, 0, "the row must be reconciled, not left behind");
}

#[tokio::test]
async fn a_stale_job_deletes_nothing() {
    let fixture = fixture().await;
    let id = seed(&fixture, "/api/file/uploads/a.txt", "ready").await;
    // The row was restored to `ready` after the job was written. The payload still
    // names a real object, so acting on it would delete a live attachment.
    enqueue(&fixture, id, "/api/file/uploads/a.txt", "ready").await;

    let report = drain(&fixture).await;
    assert_eq!(report.succeeded, 1, "a stale job is done, not failed");
    assert!(
        fixture.directory.join("files/uploads/a.txt").exists(),
        "a stale payload must not delete anything"
    );
    let rows: i64 =
        sqlx::query_scalar::<sqlx::Sqlite, i64>(r#"SELECT count(*) FROM "attachments""#)
            .fetch_one(fixture.database.pool())
            .await
            .expect("count");
    assert_eq!(rows, 1, "the live row stays");
}

#[tokio::test]
async fn a_path_that_is_not_local_is_refused_without_losing_the_row() {
    let fixture = fixture().await;
    let id = seed(&fixture, "/api/s3file/uploads/a.txt", "ready").await;
    enqueue(&fixture, id, "/api/s3file/uploads/a.txt", "delete_pending").await;

    let report = drain(&fixture).await;
    assert_eq!(
        report.retried, 1,
        "an S3 path cannot be resolved here, so the job is retried: {report:?}"
    );
    let rows: i64 =
        sqlx::query_scalar::<sqlx::Sqlite, i64>(r#"SELECT count(*) FROM "attachments""#)
            .fetch_one(fixture.database.pool())
            .await
            .expect("count");
    assert_eq!(rows, 1, "a failed delete must keep the row for the retry");
}
