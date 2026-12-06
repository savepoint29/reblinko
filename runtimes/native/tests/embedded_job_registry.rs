//! What the embedded engine's job registry actually contains.
//!
//! This is a wiring test, and it exists because wiring is where the bug was:
//! `embedding.upsert` had a handler, unit tests and a rebuild path, and the runtime
//! never registered it. A SQLite deployment therefore queued an embedding job on
//! every note write and let it die on its final attempt - with no error anywhere,
//! because an unregistered kind is not an error until something claims it.
//!
//! The expected list is written out rather than derived from the registry, so
//! removing a registration fails here instead of quietly shrinking the capability
//! set the startup warning prints.
use std::sync::Arc;

use blinko_infra::sqlite::database::SqliteDatabase;
use blinko_infra::storage::LocalStorage;
use blinko_infra::worker::JobHandlerRegistry;
use blinko_native::{DatabaseHandle, register_embedded_job_handlers};

#[tokio::test]
async fn the_embedded_registry_registers_every_kind_the_engine_can_run() {
    let directory = std::env::temp_dir().join(format!("blinko-registry-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let database_path = directory.join("blinko.db");
    let database = SqliteDatabase::open(database_path.to_string_lossy().as_ref())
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
    .expect("registers the embedded handlers");

    assert_eq!(
        registry.supported_kinds(),
        vec![
            "attachment.object_cleanup",
            "attachment.object_delete",
            "backup.create",
            "embedding.rebuild",
            "embedding.upsert",
            "export.notes",
            "import.notes",
            "organization.generate",
            "scheduled.archive",
            "webhook.delivery",
        ],
        "the registry is the capability set the startup warning advertises"
    );

    // The registration also has to leave the artifact directory usable, or the first
    // backup fails at publish time rather than at startup.
    let metadata = std::fs::symlink_metadata(directory.join("operations")).expect("artifact root");
    assert!(metadata.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o700,
            "the artifact directory holds database copies and must stay private"
        );
    }

    // Registering twice must be refused: a second registration of the same kind is a
    // contradiction, not a no-op, and `JobHandlerRegistry` says so.
    let error = register_embedded_job_handlers(
        &mut registry,
        database.pool().clone(),
        directory.join("operations"),
        DatabaseHandle::Sqlite(database.pool().clone()),
        Arc::new(LocalStorage::new(directory.join("files"), 8 * 1024 * 1024)),
    )
    .await
    .expect_err("a duplicate registration must be refused");
    assert!(
        error.to_string().contains("already registered"),
        "unexpected error: {error}"
    );

    drop(database);
    let _ = std::fs::remove_dir_all(&directory);
}
