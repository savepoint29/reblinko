use std::{path::PathBuf, sync::Arc, time::Duration};

use blinko_contract::jobs::{
    ATTACHMENT_OBJECT_CLEANUP_JOB, ATTACHMENT_OBJECT_DELETE_JOB, attachment_object_cleanup_job,
    attachment_object_delete_job,
};
use blinko_core::ports::storage::{ObjectStorage, StorageKey, StoragePutOptions, StorageStream};
use blinko_infra::{
    attachment_jobs::register_attachment_job_handlers,
    config::AppConfig,
    jobs::{EnqueueOptions, RetryPolicy, enqueue_job_with_options},
    postgres::Database,
    storage::LocalStorage,
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick},
};
use bytes::Bytes;
use futures_util::stream;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn p5_attachment_job_handlers_contract() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    let namespace = format!("p5.3.{}", Uuid::new_v4());
    let root = temp_root();
    let storage = Arc::new(LocalStorage::new(&root, 1024 * 1024));
    storage.health().await.expect("storage health");

    let account_id = insert_account(database.pool(), &namespace).await;
    let mut registry = JobHandlerRegistry::new();
    register_attachment_job_handlers(&mut registry, database.pool().clone(), storage.clone())
        .expect("register attachment handlers");

    // 1. delete handler removes object and matching delete_pending metadata.
    let delete_path = "/api/file/uploads/delete.txt";
    put_object(&storage, delete_path, b"delete me").await;
    let delete_id =
        insert_attachment(database.pool(), account_id, delete_path, "delete_pending").await;
    enqueue_attachment_job(
        database.pool(),
        attachment_object_delete_job(delete_id, Some(account_id), delete_path, "test delete"),
        3,
        format!("{namespace}:delete"),
    )
    .await;
    assert_eq!(
        worker_tick(database.pool(), &registry, quick_config())
            .await
            .expect("delete tick"),
        WorkerTick::Succeeded(job_id_for(database.pool(), &format!("{namespace}:delete")).await)
    );
    assert!(
        !storage
            .exists(&key(delete_path))
            .await
            .expect("delete exists")
    );
    assert!(!attachment_exists(database.pool(), delete_id).await);

    // 2. cleanup handler removes a failed-upload orphan and metadata.
    let cleanup_path = "/api/file/uploads/cleanup.txt";
    put_object(&storage, cleanup_path, b"cleanup me").await;
    let cleanup_id = insert_attachment(database.pool(), account_id, cleanup_path, "failed").await;
    enqueue_attachment_job(
        database.pool(),
        attachment_object_cleanup_job(cleanup_id, Some(account_id), cleanup_path, "failed upload"),
        3,
        format!("{namespace}:cleanup"),
    )
    .await;
    assert!(matches!(
        worker_tick(database.pool(), &registry, quick_config())
            .await
            .expect("cleanup tick"),
        WorkerTick::Succeeded(_)
    ));
    assert!(
        !storage
            .exists(&key(cleanup_path))
            .await
            .expect("cleanup exists")
    );
    assert!(!attachment_exists(database.pool(), cleanup_id).await);

    // 3. Missing physical object is idempotent success; metadata is reconciled.
    let missing_path = "/api/file/uploads/missing.txt";
    let missing_id =
        insert_attachment(database.pool(), account_id, missing_path, "delete_pending").await;
    enqueue_attachment_job(
        database.pool(),
        attachment_object_delete_job(missing_id, Some(account_id), missing_path, "missing object"),
        3,
        format!("{namespace}:missing"),
    )
    .await;
    assert!(matches!(
        worker_tick(database.pool(), &registry, quick_config())
            .await
            .expect("missing tick"),
        WorkerTick::Succeeded(_)
    ));
    assert!(!attachment_exists(database.pool(), missing_id).await);

    // 4. A transient storage failure records storageError, retries, and later succeeds.
    let transient_path = "/api/file/uploads/transient";
    let transient_key = key(transient_path);
    let transient_fs_path = root.join(transient_key.as_str());
    tokio::fs::create_dir_all(&transient_fs_path)
        .await
        .expect("create blocking directory");
    let transient_id = insert_attachment(
        database.pool(),
        account_id,
        transient_path,
        "delete_pending",
    )
    .await;
    let transient_job_id = enqueue_attachment_job(
        database.pool(),
        attachment_object_delete_job(
            transient_id,
            Some(account_id),
            transient_path,
            "transient failure",
        ),
        3,
        format!("{namespace}:transient"),
    )
    .await;
    assert_eq!(
        worker_tick(database.pool(), &registry, quick_config())
            .await
            .expect("transient retry tick"),
        WorkerTick::Retried(transient_job_id)
    );
    let transient_row: (String, Option<String>, String) = sqlx::query_as(
        r#"SELECT "storageState", "storageError", state
           FROM "attachments"
           JOIN jobs ON jobs.id = $2
           WHERE "attachments"."id" = $1"#,
    )
    .bind(transient_id)
    .bind(transient_job_id)
    .fetch_one(database.pool())
    .await
    .expect("transient row");
    assert_eq!(transient_row.0, "delete_pending");
    assert!(
        transient_row
            .1
            .as_deref()
            .is_some_and(|value| value.contains("storage delete failed"))
    );
    assert_eq!(transient_row.2, "pending");

    tokio::fs::remove_dir_all(&transient_fs_path)
        .await
        .expect("remove blocking directory");
    put_object(&storage, transient_path, b"retry succeeds").await;
    make_job_available(database.pool(), transient_job_id).await;
    assert_eq!(
        worker_tick(database.pool(), &registry, quick_config())
            .await
            .expect("transient success tick"),
        WorkerTick::Succeeded(transient_job_id)
    );
    assert!(!attachment_exists(database.pool(), transient_id).await);

    // 5. Final storage failure dead-letters while preserving tombstone + storageError.
    let final_path = "/api/file/uploads/final-failure";
    let final_key = key(final_path);
    let final_fs_path = root.join(final_key.as_str());
    tokio::fs::create_dir_all(&final_fs_path)
        .await
        .expect("create final blocking directory");
    let final_id = insert_attachment(database.pool(), account_id, final_path, "failed").await;
    let final_job_id = enqueue_attachment_job(
        database.pool(),
        attachment_object_cleanup_job(
            final_id,
            Some(account_id),
            final_path,
            "final storage failure",
        ),
        1,
        format!("{namespace}:final"),
    )
    .await;
    assert_eq!(
        worker_tick(database.pool(), &registry, quick_config())
            .await
            .expect("final failure tick"),
        WorkerTick::Dead(final_job_id)
    );
    let final_row: (String, Option<String>, String) = sqlx::query_as(
        r#"SELECT "storageState", "storageError", state
           FROM "attachments"
           JOIN jobs ON jobs.id = $2
           WHERE "attachments"."id" = $1"#,
    )
    .bind(final_id)
    .bind(final_job_id)
    .fetch_one(database.pool())
    .await
    .expect("final failure row");
    assert_eq!(final_row.0, "failed");
    assert!(final_row.1.is_some());
    assert_eq!(final_row.2, "dead");

    // 6. A stale job cannot delete a repaired ready attachment/object.
    let stale_path = "/api/file/uploads/stale.txt";
    put_object(&storage, stale_path, b"must survive").await;
    let stale_id = insert_attachment(database.pool(), account_id, stale_path, "ready").await;
    let stale_job_id = enqueue_attachment_job(
        database.pool(),
        attachment_object_delete_job(stale_id, Some(account_id), stale_path, "stale delete"),
        3,
        format!("{namespace}:stale"),
    )
    .await;
    assert_eq!(
        worker_tick(database.pool(), &registry, quick_config())
            .await
            .expect("stale tick"),
        WorkerTick::Succeeded(stale_job_id)
    );
    assert!(attachment_exists(database.pool(), stale_id).await);
    assert!(
        storage
            .exists(&key(stale_path))
            .await
            .expect("stale object")
    );

    cleanup(database.pool(), &namespace, account_id).await;
    let _ = tokio::fs::remove_dir_all(&root).await;
}

fn quick_config() -> WorkerConfig {
    WorkerConfig {
        poll_interval: Duration::from_millis(10),
        lease_duration: Duration::from_millis(500),
        heartbeat_interval: Duration::from_millis(100),
        shutdown_grace: Duration::from_millis(500),
        retry_policy: RetryPolicy {
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
    }
}

fn temp_root() -> PathBuf {
    std::env::temp_dir().join(format!("blinko-p5-attachment-jobs-{}", Uuid::new_v4()))
}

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

async fn insert_account(pool: &sqlx::PgPool, name: &str) -> i64 {
    let id: i32 = sqlx::query_scalar(
        r#"INSERT INTO "accounts" ("name", "nickname", "role", "updatedAt")
           VALUES ($1, $1, 'user', now()) RETURNING "id""#,
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("insert account");
    i64::from(id)
}

async fn insert_attachment(pool: &sqlx::PgPool, account_id: i64, path: &str, state: &str) -> i64 {
    let id: i32 = sqlx::query_scalar(
        r#"INSERT INTO "attachments"
              ("name", "path", "size", "type", "accountId", "storageState", "updatedAt")
           VALUES ($1, $1, 1, 'application/octet-stream', $2, $3, now())
           RETURNING "id""#,
    )
    .bind(path)
    .bind(i32::try_from(account_id).expect("account id"))
    .bind(state)
    .fetch_one(pool)
    .await
    .expect("insert attachment");
    i64::from(id)
}

async fn enqueue_attachment_job(
    pool: &sqlx::PgPool,
    job: blinko_contract::jobs::JobSpec,
    max_attempts: i32,
    idempotency_key: String,
) -> i64 {
    let mut connection = pool.acquire().await.expect("job connection");
    enqueue_job_with_options(
        &mut connection,
        &job,
        &EnqueueOptions {
            max_attempts,
            idempotency_key: Some(idempotency_key),
            ..EnqueueOptions::default()
        },
    )
    .await
    .expect("enqueue attachment job")
}

async fn job_id_for(pool: &sqlx::PgPool, idempotency_key: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM jobs WHERE idempotency_key = $1")
        .bind(idempotency_key)
        .fetch_one(pool)
        .await
        .expect("job id")
}

async fn attachment_exists(pool: &sqlx::PgPool, attachment_id: i64) -> bool {
    sqlx::query_scalar::<_, bool>(r#"SELECT EXISTS(SELECT 1 FROM "attachments" WHERE "id" = $1)"#)
        .bind(attachment_id)
        .fetch_one(pool)
        .await
        .expect("attachment exists")
}

async fn make_job_available(pool: &sqlx::PgPool, job_id: i64) {
    sqlx::query("UPDATE jobs SET available_at = now() - interval '1 second' WHERE id = $1")
        .bind(job_id)
        .execute(pool)
        .await
        .expect("make job available");
}

async fn cleanup(pool: &sqlx::PgPool, namespace: &str, account_id: i64) {
    sqlx::query("DELETE FROM jobs WHERE idempotency_key LIKE $1")
        .bind(format!("{namespace}:%"))
        .execute(pool)
        .await
        .expect("cleanup jobs");
    sqlx::query(r#"DELETE FROM "attachments" WHERE "accountId" = $1"#)
        .bind(i32::try_from(account_id).expect("account id"))
        .execute(pool)
        .await
        .expect("cleanup attachments");
    sqlx::query(r#"DELETE FROM "accounts" WHERE "id" = $1"#)
        .bind(i32::try_from(account_id).expect("account id"))
        .execute(pool)
        .await
        .expect("cleanup account");
}

#[test]
fn attachment_job_kinds_remain_frozen() {
    assert_eq!(ATTACHMENT_OBJECT_DELETE_JOB, "attachment.object_delete");
    assert_eq!(ATTACHMENT_OBJECT_CLEANUP_JOB, "attachment.object_cleanup");
}
