//! Deleting a note has to reclaim its object on the embedded engine.
//!
//! The PostgreSQL handler was covered; the embedded path was not, and the failure it
//! guards against is silent: the row waits in `delete_pending`, the job retries until it
//! is dead, and the file stays on disk forever. So this asserts on the file itself, not
//! only on the job's outcome.
use std::{path::PathBuf, sync::Arc, time::Duration};

use blinko_contract::jobs::{ATTACHMENT_OBJECT_DELETE_JOB, attachment_object_delete_job};
use blinko_core::ports::storage::{ObjectStorage, StorageKey, StoragePutOptions, StorageStream};
use blinko_infra::{
    sqlite::{attachment_jobs, database::SqliteDatabase, queue::SqliteJobQueue},
    storage::LocalStorage,
    worker::{DrainBudget, JobHandlerRegistry, WorkerConfig, drain_once},
};
use bytes::Bytes;
use futures_util::stream;

fn key(path: &str) -> StorageKey {
    StorageKey::parse(
        path.strip_prefix("/api/file/")
            .expect("test path is local")
            .to_owned(),
    )
    .expect("valid storage key")
}

async fn put_object(storage: &LocalStorage, path: &str, bytes: &'static [u8]) {
    storage
        .put(
            &key(path),
            Box::pin(stream::iter(vec![Ok(Bytes::from_static(bytes))])) as StorageStream,
            StoragePutOptions {
                expected_size: Some(bytes.len() as u64),
            },
        )
        .await
        .expect("put test object");
}

struct Fixture {
    database: SqliteDatabase,
    storage: Arc<LocalStorage>,
    registry: JobHandlerRegistry,
    root: PathBuf,
    database_path: PathBuf,
}

async fn fixture() -> Fixture {
    let root = std::env::temp_dir().join(format!("blinko-attach-{}", uuid::Uuid::new_v4()));
    let database_path = root.join("app.db");
    std::fs::create_dir_all(&root).expect("root");
    let database = SqliteDatabase::open(database_path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    let storage = Arc::new(LocalStorage::new(root.join("files"), 1024 * 1024));
    storage.health().await.expect("storage health");
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO accounts(id,name,nickname,password,role) VALUES(1,'owner','owner','x','user')",
    )
    .execute(database.pool())
    .await
    .expect("account");
    let mut registry = JobHandlerRegistry::new();
    attachment_jobs::register(&mut registry, database.pool().clone(), storage.clone())
        .expect("registers attachment handlers");
    Fixture {
        database,
        storage,
        registry,
        root,
        database_path,
    }
}

impl Fixture {
    async fn attachment(&self, path: &str) -> i64 {
        sqlx::query_scalar::<sqlx::Sqlite, i64>(
            "INSERT INTO attachments(noteId,path,\"storageState\",type,accountId,name,size) \
             VALUES(NULL,?1,'delete_pending','file',1,'delete.txt',9) RETURNING id",
        )
        .bind(path)
        .fetch_one(self.database.pool())
        .await
        .expect("attachment row")
    }

    async fn enqueue(&self, attachment: i64, path: &str) {
        let job =
            attachment_object_delete_job(attachment, Some(1), path.to_owned(), "note removed");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis() as i64;
        sqlx::query::<sqlx::Sqlite>("INSERT INTO jobs(kind,payload,available_at) VALUES(?1,?2,?3)")
            .bind(job.kind)
            .bind(job.payload.to_string())
            .bind(now)
            .execute(self.database.pool())
            .await
            .expect("enqueues the delete");
    }

    async fn drain(&self) -> blinko_infra::worker::DrainReport {
        let queue = SqliteJobQueue::new(self.database.pool().clone());
        let barrier = self.database.barrier();
        drain_once(
            &queue,
            barrier.as_ref(),
            &self.registry,
            WorkerConfig {
                poll_interval: Duration::from_millis(1),
                ..WorkerConfig::default()
            },
            DrainBudget::default(),
        )
        .await
        .expect("drains")
    }

    async fn cleanup(self) {
        let Fixture {
            database,
            database_path,
            root,
            ..
        } = self;
        database.pool().close().await;
        let _ = std::fs::remove_file(&database_path);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[tokio::test]
async fn the_object_is_removed_and_the_row_with_it() {
    let f = fixture().await;
    let path = "/api/file/uploads/delete.txt";
    put_object(&f.storage, path, b"delete me").await;
    let attachment = f.attachment(path).await;
    f.enqueue(attachment, path).await;

    let report = f.drain().await;
    assert_eq!(report.succeeded, 1, "report: {report:?}");

    assert!(
        !f.storage.exists(&key(path)).await.expect("exists"),
        "the object must not survive the note it belonged to"
    );
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments WHERE id=?1")
        .bind(attachment)
        .fetch_one(f.database.pool())
        .await
        .expect("counts");
    assert_eq!(remaining, 0, "the row must go with the object");
    f.cleanup().await;
}

/// A payload that no longer matches its row must not delete anything: the row may have
/// been re-uploaded since, and the payload alone is not evidence the object is garbage.
#[tokio::test]
async fn a_stale_payload_deletes_nothing() {
    let f = fixture().await;
    let path = "/api/file/uploads/stale.txt";
    put_object(&f.storage, path, b"still wanted").await;
    let attachment = f.attachment(path).await;
    // The row moved on after the job was written.
    sqlx::query::<sqlx::Sqlite>("UPDATE attachments SET \"storageState\"='ready' WHERE id=?1")
        .bind(attachment)
        .execute(f.database.pool())
        .await
        .expect("restores the row");
    f.enqueue(attachment, path).await;

    let _ = f.drain().await;

    assert!(
        f.storage.exists(&key(path)).await.expect("exists"),
        "a stale job must not delete a live object"
    );
    assert_eq!(
        ATTACHMENT_OBJECT_DELETE_JOB, "attachment.object_delete",
        "the kind string is part of the contract"
    );
    f.cleanup().await;
}
