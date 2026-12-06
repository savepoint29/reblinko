//! SQLite backup via `VACUUM INTO`.
//!
//! PostgreSQL backups use `pg_dump`; SQLite's equivalent is `VACUUM INTO`, which
//! writes a transactionally consistent copy without blocking readers and without
//! the "copy the file while it is being written" hazard of a filesystem copy.
//!
//! Three details are not optional:
//!
//! - **`wal_checkpoint(TRUNCATE)` first.** In WAL mode a plain file copy can miss
//!   committed pages that still live in the `-wal` file. The checkpoint forces them
//!   into the database file, and `VACUUM INTO` then reads a state that includes every
//!   committed transaction.
//! - **Verify the result, not the command.** `VACUUM INTO` returning success means a
//!   file was written, not that it opens. The archive is reopened read-only and
//!   `PRAGMA integrity_check` must answer `ok`; a backup that cannot be opened is
//!   worse than no backup, because it suppresses the alarm.
//! - **Never trust a successful return code on its own.** Against an in-memory
//!   database SQLite reports success for `VACUUM INTO` and writes no file at all
//!   (measured with sqlx 0.8.6 / SQLite 3.45.1: `Ok(changes: 0)`, no archive, for
//!   bound parameters, literals and raw SQL alike). The metadata check below turns
//!   that silent success into an error, and the backup tests use a file-backed pool
//!   - the shape production actually has.
//!
//! Restore is deliberately not implemented here: replacing a live SQLite database
//! requires stopping every writer and the HTTP process, which is an operational
//! procedure (`docs/deployment/SQLITE.md`), not a function a request can call.

use std::path::{Path, PathBuf};

use blinko_core::{AppError, AppResult};
use sqlx::{Sqlite, SqlitePool, sqlite::SqlitePoolOptions};

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite backup", error.to_string())
}

/// What the backup wrote, so an operator can see it is not empty and a caller can
/// record it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqliteBackup {
    pub path: PathBuf,
    pub bytes: u64,
    /// `PRAGMA user_version` of the source. The SQLite schema is not versioned by a
    /// migration table yet, so this is 0 today; it is recorded so a future versioning
    /// scheme does not have to change the manifest shape.
    pub user_version: i64,
    pub tables: i64,
}

/// Writes a consistent copy of `pool` to `path`.
///
/// `path` must not exist: `VACUUM INTO` refuses to overwrite, and silently replacing
/// a previous backup would destroy the only copy of an older state.
pub async fn backup_to(pool: &SqlitePool, path: &Path) -> AppResult<SqliteBackup> {
    if path.exists() {
        return Err(AppError::InvalidInput(format!(
            "backup target already exists: {}",
            path.display()
        )));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        return Err(AppError::InvalidInput(format!(
            "backup directory does not exist: {}",
            parent.display()
        )));
    }

    let mut connection = pool.acquire().await.map_err(db)?;
    // `TRUNCATE` also truncates the WAL file, which makes the size of the resulting
    // backup predictable and avoids leaving a large `-wal` next to it. Consume the
    // result rows so no statement is left active when VACUUM runs.
    let _: Vec<i64> = sqlx::query_scalar::<Sqlite, i64>("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_all(&mut *connection)
        .await
        .map_err(db)?;

    // A bound parameter, not string interpolation: a path containing a quote must
    // not be able to change the statement. Measured on a file-backed source,
    // `VACUUM INTO ?` writes the archive; the raw-SQL/literal variant is not
    // needed and would only add an escaping rule to maintain.
    sqlx::query::<Sqlite>("VACUUM INTO ?")
        .bind(path.to_string_lossy().as_ref())
        .execute(&mut *connection)
        .await
        .map_err(db)?;
    drop(connection);

    // The command returning `Ok` is not proof: see the module docs. This is the
    // check that catches both an empty archive and the in-memory-source no-op.
    let metadata = std::fs::metadata(path).map_err(|error| {
        AppError::unavailable(
            "sqlite backup",
            format!(
                "VACUUM INTO wrote no archive at {}: {error}",
                path.display()
            ),
        )
    })?;
    if metadata.len() == 0 {
        return Err(AppError::unavailable(
            "sqlite backup",
            "VACUUM INTO produced an empty file",
        ));
    }

    // Reopen what was written. The pool is read-write by default; a verification
    // failure must not be able to modify the archive.
    let verify = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=ro", path.display()))
        .await
        .map_err(db)?;
    let integrity: String = sqlx::query_scalar::<Sqlite, String>("PRAGMA integrity_check")
        .fetch_one(&verify)
        .await
        .map_err(db)?;
    let user_version: i64 = sqlx::query_scalar::<Sqlite, i64>("PRAGMA user_version")
        .fetch_one(&verify)
        .await
        .map_err(db)?;
    let tables: i64 = sqlx::query_scalar::<Sqlite, i64>(
        r#"SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"#,
    )
    .fetch_one(&verify)
    .await
    .map_err(db)?;
    verify.close().await;

    if integrity != "ok" {
        // Leave the file in place: an operator may still want to inspect it, and the
        // error names the reason. Deleting it would destroy evidence.
        return Err(AppError::unavailable(
            "sqlite backup",
            format!("backup failed integrity_check: {integrity}"),
        ));
    }

    Ok(SqliteBackup {
        path: path.to_path_buf(),
        bytes: metadata.len(),
        user_version,
        tables,
    })
}

/// Counts rows per table, for a manifest or a `--dry-run` report.
pub async fn table_counts(pool: &SqlitePool) -> AppResult<Vec<(String, i64)>> {
    let names: Vec<String> = sqlx::query_scalar::<Sqlite, String>(
        r#"SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"#,
    )
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let mut counts = Vec::with_capacity(names.len());
    for name in names {
        // Table names come from sqlite_master, not from input, but they still cannot
        // be bound as identifiers - quote them and double any embedded quote.
        let quoted = name.replace('"', "\"\"");
        let count: i64 =
            sqlx::query_scalar::<Sqlite, i64>(&format!(r#"SELECT count(*) FROM "{quoted}""#))
                .fetch_one(pool)
                .await
                .map_err(db)?;
        counts.push((name, count));
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::schema;

    /// The in-memory pool is fine for the checks that never run VACUUM, and is
    /// what the silent-failure regression test below uses on purpose.
    async fn memory_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in schema::ALL {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        for statement in schema::WEBHOOK_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("webhook schema applies");
        }
        pool
    }

    /// Backup tests need a real file: `VACUUM INTO` is a no-op on an in-memory
    /// database. WAL is enabled so the checkpoint is exercised too.
    async fn file_pool(name: &str) -> (SqlitePool, PathBuf) {
        let path = temp_path(&format!("source-{name}"));
        remove_database(&path);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .expect("file-backed sqlite connects");
        let _: String = sqlx::query_scalar::<Sqlite, String>("PRAGMA journal_mode=WAL")
            .fetch_one(&pool)
            .await
            .expect("wal mode");
        for statement in schema::ALL {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        for statement in schema::WEBHOOK_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("webhook schema applies");
        }
        (pool, path)
    }

    fn temp_path(name: &str) -> PathBuf {
        let unique = format!("blinko-sqlite-backup-{}-{name}.db", std::process::id());
        std::env::temp_dir().join(unique)
    }

    fn remove_database(path: &Path) {
        for suffix in ["", "-wal", "-shm"] {
            let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
            if candidate.exists() {
                std::fs::remove_file(&candidate).expect("cleanup");
            }
        }
    }

    #[tokio::test]
    async fn the_archive_opens_and_contains_the_committed_rows() {
        let (pool, source) = file_pool("roundtrip").await;
        sqlx::query::<Sqlite>(r#"INSERT INTO "notes"("content","accountId") VALUES('kept',7)"#)
            .execute(&pool)
            .await
            .expect("note");

        let path = temp_path("roundtrip");
        let backup = backup_to(&pool, &path).await.expect("backup");
        assert!(backup.bytes > 0);
        assert!(backup.tables > 0, "the schema must be in the archive");

        // Read the archive through a fresh connection: this is what a restore would
        // do, and it is the only check that proves the file is usable.
        let restored = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("archive opens");
        let content: String =
            sqlx::query_scalar::<Sqlite, String>(r#"SELECT "content" FROM "notes" LIMIT 1"#)
                .fetch_one(&restored)
                .await
                .expect("note row");
        assert_eq!(content, "kept");
        restored.close().await;

        pool.close().await;
        std::fs::remove_file(&path).expect("cleanup");
        remove_database(&source);
    }

    #[tokio::test]
    async fn an_existing_target_is_refused_instead_of_overwritten() {
        let (pool, source) = file_pool("existing").await;
        let path = temp_path("existing");
        std::fs::write(&path, b"previous backup").expect("seed file");

        let error = backup_to(&pool, &path).await.expect_err("must refuse");
        assert!(error.to_string().contains("already exists"));
        assert_eq!(
            std::fs::read(&path).expect("read"),
            b"previous backup",
            "the previous backup must be untouched"
        );
        pool.close().await;
        std::fs::remove_file(&path).expect("cleanup");
        remove_database(&source);
    }

    #[tokio::test]
    async fn a_missing_directory_is_reported_before_vacuum_runs() {
        let (pool, source) = file_pool("missing").await;
        let path = temp_path("missing").join("nested").join("backup.db");
        let error = backup_to(&pool, &path).await.expect_err("must refuse");
        assert!(error.to_string().contains("does not exist"));
        pool.close().await;
        remove_database(&source);
    }

    #[tokio::test]
    async fn an_in_memory_source_does_not_report_a_successful_backup() {
        let pool = memory_pool().await;
        let path = temp_path("memory-source");
        let error = backup_to(&pool, &path)
            .await
            .expect_err("must not claim success");
        assert!(
            error.to_string().contains("wrote no archive"),
            "unexpected error: {error}"
        );
        assert!(!path.exists(), "a no-op VACUUM must not leave a file");
        pool.close().await;
    }

    #[tokio::test]
    async fn table_counts_include_rows_written_after_schema_creation() {
        let pool = memory_pool().await;
        sqlx::query::<Sqlite>(r#"INSERT INTO "notes"("content","accountId") VALUES('a',7)"#)
            .execute(&pool)
            .await
            .expect("note");
        sqlx::query::<Sqlite>(r#"INSERT INTO "notes"("content","accountId") VALUES('b',7)"#)
            .execute(&pool)
            .await
            .expect("note");

        let counts = table_counts(&pool).await.expect("counts");
        let notes = counts
            .iter()
            .find(|(name, _)| name == "notes")
            .map(|(_, count)| *count)
            .expect("notes table");
        assert_eq!(notes, 2);
        pool.close().await;
    }
}
