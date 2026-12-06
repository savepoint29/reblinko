//! Managed, checksummed SQLite bootstrap. Never adopts an unmanaged database.
use crate::barrier::{BarrierGuard, WriteBarrier};
use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use sha2::{Digest, Sha256};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::{str::FromStr, sync::Arc, time::Duration};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub statements: &'static [&'static str],
}
impl Migration {
    fn checksum(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(self.name.as_bytes());
        for statement in self.statements {
            digest.update((statement.len() as u64).to_be_bytes());
            digest.update(statement.as_bytes());
        }
        hex::encode(digest.finalize())
    }
}
#[derive(Clone, Debug)]
pub struct SqliteDatabase {
    pool: SqlitePool,
    barrier: Arc<ManagedBarrier>,
}
impl SqliteDatabase {
    /// Opens the database and applies pending migrations.
    ///
    /// Used by tests and tooling. The runtime uses [`open_unmigrated`] and decides
    /// separately, because a deployment configured to skip migrations must not have
    /// them applied behind its back.
    pub async fn open(path: impl AsRef<str>) -> AppResult<Self> {
        let path = path.as_ref();
        let options = if path.starts_with("sqlite:") {
            SqliteConnectOptions::from_str(path).map_err(db_error)?
        } else {
            SqliteConnectOptions::new().filename(path)
        }
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(db_error)?;
        if let Err(error) = migrate(&pool, super::schema::MIGRATIONS).await {
            pool.close().await;
            return Err(error);
        }
        Ok(Self {
            pool,
            barrier: Arc::new(ManagedBarrier::default()),
        })
    }

    /// Opens the database without touching the schema.
    ///
    /// The schema is then whatever was on disk. Callers decide whether to migrate
    /// ([`migrate`]) or to require an already-current schema ([`verify_current`]).
    pub async fn open_unmigrated(path: impl AsRef<str>) -> AppResult<Self> {
        let path = path.as_ref();
        let options = if path.starts_with("sqlite:") {
            SqliteConnectOptions::from_str(path).map_err(db_error)?
        } else {
            SqliteConnectOptions::new().filename(path)
        }
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(db_error)?;
        Ok(Self {
            pool,
            barrier: Arc::new(ManagedBarrier::default()),
        })
    }

    /// Applies pending migrations. Idempotent.
    pub async fn migrate(&self) -> AppResult<()> {
        migrate(&self.pool, super::schema::MIGRATIONS).await
    }

    /// Requires the schema to be current, without changing it.
    ///
    /// This is the `BLINKO_MIGRATE=skip` path: a deployment that cold-starts many
    /// instances must not race an upgrade, but it also must not silently serve an old
    /// schema. Missing or drifted migrations are reported, never repaired here.
    pub async fn verify_current(&self) -> AppResult<()> {
        let present: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='_blinko_migrations'",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(db_error)?;
        if present == 0 {
            return Err(invalid(
                "schema is not initialised; run `blinko-native migrate` first",
            ));
        }
        let applied: Vec<(i64, String, String)> =
            sqlx::query_as("SELECT version,name,checksum FROM _blinko_migrations ORDER BY version")
                .fetch_all(&self.pool)
                .await
                .map_err(db_error)?;
        let expected = super::schema::MIGRATIONS;
        if applied.len() != expected.len() {
            return Err(invalid(&format!(
                "schema is at version {} but this build expects {}",
                applied.len(),
                expected.len()
            )));
        }
        for (index, (version, name, checksum)) in applied.iter().enumerate() {
            let migration = &expected[index];
            if *version != migration.version
                || name != migration.name
                || *checksum != migration.checksum()
            {
                return Err(invalid(&format!(
                    "migration {} does not match the recorded checksum",
                    migration.version
                )));
            }
        }
        Ok(())
    }

    /// The highest applied migration version, or zero for an uninitialised file.
    pub async fn schema_version(&self) -> AppResult<i64> {
        let present: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='_blinko_migrations'",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(db_error)?;
        if present == 0 {
            return Ok(0);
        }
        sqlx::query_scalar("SELECT coalesce(max(version),0) FROM _blinko_migrations")
            .fetch_one(&self.pool)
            .await
            .map_err(db_error)
    }
    /// Assemble ports with the same process-local barrier as this managed handle.
    /// Separate processes/opens are not coordinated: restore remains offline.
    pub async fn repositories(&self) -> AppResult<crate::backend::Repositories> {
        let mut repositories = crate::backend::sqlite_repositories(&self.pool, true).await?;
        repositories.barrier = self.barrier();
        Ok(repositories)
    }
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
    pub fn barrier(&self) -> Arc<dyn WriteBarrier> {
        self.barrier.clone()
    }
}
fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite database", error.to_string())
}
fn invalid(message: &str) -> AppError {
    AppError::Internal(format!("SQLite schema: {message}"))
}
async fn migrate(pool: &SqlitePool, registry: &[Migration]) -> AppResult<()> {
    for (index, migration) in registry.iter().enumerate() {
        if migration.version != index as i64 + 1 {
            return Err(invalid(
                "migration registry must be contiguous from version 1",
            ));
        }
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
    let managed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='_blinko_migrations'",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(db_error)?;
    if managed == 0 {
        let objects: i64 =
            sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'")
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
        if objects != 0 {
            return Err(invalid("refusing to adopt nonempty unmanaged database"));
        }
        sqlx::query("CREATE TABLE _blinko_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL, checksum TEXT NOT NULL, applied_at INTEGER NOT NULL)").execute(&mut *tx).await.map_err(db_error)?;
    }
    let applied: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT version,name,checksum FROM _blinko_migrations ORDER BY version")
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
    for (index, (version, name, checksum)) in applied.iter().enumerate() {
        let Some(migration) = registry.get(index) else {
            return Err(invalid("database schema is newer than this binary"));
        };
        if *version != migration.version
            || name != migration.name
            || checksum != &migration.checksum()
        {
            return Err(invalid("migration history or checksum mismatch"));
        }
    }
    for migration in &registry[applied.len()..] {
        for statement in migration.statements {
            sqlx::query(statement)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        sqlx::query(
            "INSERT INTO _blinko_migrations(version,name,checksum,applied_at) VALUES(?,?,?,?)",
        )
        .bind(migration.version)
        .bind(migration.name)
        .bind(migration.checksum())
        .bind(chrono::Utc::now().timestamp_millis())
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    }
    tx.commit().await.map_err(db_error)
}
#[derive(Debug, Default)]
struct ManagedBarrier {
    lock: Arc<RwLock<()>>,
}
struct SharedGuard {
    _guard: OwnedRwLockReadGuard<()>,
}
struct ExclusiveGuard {
    _guard: OwnedRwLockWriteGuard<()>,
}
impl BarrierGuard for SharedGuard {}
impl BarrierGuard for ExclusiveGuard {}
#[async_trait]
impl WriteBarrier for ManagedBarrier {
    async fn enter_shared(&self) -> AppResult<Option<Box<dyn BarrierGuard>>> {
        Ok(self
            .lock
            .clone()
            .try_read_owned()
            .ok()
            .map(|guard| Box::new(SharedGuard { _guard: guard }) as Box<dyn BarrierGuard>))
    }
    async fn enter_exclusive(&self) -> AppResult<Box<dyn BarrierGuard>> {
        Ok(Box::new(ExclusiveGuard {
            _guard: self.lock.clone().write_owned().await,
        }))
    }
    async fn is_paused(&self) -> AppResult<bool> {
        Ok(self.lock.try_read().is_err())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_migration_rolls_back_schema_and_history() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let registry = [Migration {
            version: 1,
            name: "broken",
            statements: &[
                "CREATE TABLE probe(value TEXT)",
                "INSERT INTO missing_table VALUES(1)",
            ],
        }];
        assert!(migrate(&pool, &registry).await.is_err());
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('probe','_blinko_migrations')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn append_only_upgrade_and_newer_history_are_checked() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let registry = [
            Migration {
                version: 1,
                name: "base",
                statements: &["CREATE TABLE probe(value TEXT)"],
            },
            Migration {
                version: 2,
                name: "upgrade",
                statements: &["ALTER TABLE probe ADD COLUMN version INTEGER NOT NULL DEFAULT 1"],
            },
        ];
        migrate(&pool, &registry[..1]).await.unwrap();
        sqlx::query("INSERT INTO probe(value) VALUES('preserved')")
            .execute(&pool)
            .await
            .unwrap();
        migrate(&pool, &registry).await.unwrap();
        assert_eq!(
            sqlx::query_as::<_, (String, i64)>("SELECT value,version FROM probe")
                .fetch_one(&pool)
                .await
                .unwrap(),
            ("preserved".into(), 1)
        );
        assert!(migrate(&pool, &registry[..1]).await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM _blinko_migrations")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
    }

    /// `BLINKO_MIGRATE=skip` must not initialise a fresh file. Before this was fixed,
    /// opening migrated behind the operator's back and the skip policy was unobservable.
    #[tokio::test]
    async fn an_unmigrated_open_does_not_apply_migrations() {
        let path = std::env::temp_dir().join(format!("blinko-skip-{}.db", uuid::Uuid::new_v4()));
        let database = SqliteDatabase::open_unmigrated(path.to_string_lossy().as_ref())
            .await
            .expect("opens");
        let error = database
            .verify_current()
            .await
            .expect_err("an empty file cannot be current");
        assert!(
            format!("{error}").contains("not initialised"),
            "the message must tell the operator what to run: {error}"
        );
        assert_eq!(database.schema_version().await.expect("version"), 0);

        database.migrate().await.expect("migrates on request");
        database.verify_current().await.expect("now current");
        assert_eq!(
            database.schema_version().await.expect("version"),
            super::super::schema::MIGRATIONS.len() as i64
        );

        drop(database);
        let _ = std::fs::remove_file(&path);
    }
}
