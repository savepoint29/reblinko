use blinko_core::{AppError, AppResult};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};

use crate::config::AppConfig;

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

#[derive(Clone, Debug)]
pub struct Database {
    pool: PgPool,
    maintenance: crate::maintenance::Maintenance,
}

impl Database {
    pub async fn connect(config: &AppConfig) -> AppResult<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(config.database_max_connections)
            .connect(&config.database_url)
            .await
            .map_err(|error| AppError::unavailable("postgres", error.to_string()))?;

        Ok(Self {
            maintenance: crate::maintenance::Maintenance::new(&pool),
            pool,
        })
    }

    pub async fn migrate(&self) -> AppResult<()> {
        // Exclusive, not shared: a shared advisory lock is compatible with itself,
        // so several instances cold-starting together would run DDL concurrently and
        // collide in the catalog (observed as a duplicate key on pg_type_typname_nsp_index).
        // The exclusive lock serialises them; the waiters then find the migrations
        // already applied and do nothing.
        let _guard = self.maintenance.exclusive().await?;
        prepare_legacy_schema(&self.pool).await?;
        MIGRATOR
            .run(&self.pool)
            .await
            .map_err(|error| self.explain_migration_error(error))
    }

    /// sqlx reports "migration N was previously applied but is missing in the
    /// resolved migrations" when the database is *ahead* of this binary. That
    /// happens whenever two branches share one database and the other branch
    /// carries a newer migration. The raw text reads like a missing file, so
    /// operators look in the wrong place; name the real situation instead.
    fn explain_migration_error(&self, error: sqlx::migrate::MigrateError) -> AppError {
        let raw = error.to_string();
        if let Some(version) = migration_ahead_version(&raw) {
            return AppError::Configuration(format!(
                "database is already at migration {version}, but this binary only provides up to \
                 migration {}; a newer schema was applied, most likely by another branch or \
                 deployment that shares this database. Point this environment at its own empty \
                 database, or deploy a binary that includes migration {version}.",
                current_schema_version()
            ));
        }
        AppError::unavailable("postgres migrations", raw)
    }

    pub async fn ready(&self) -> AppResult<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map_err(|error| AppError::unavailable("postgres", error.to_string()))?;

        Ok(())
    }

    /// Fail fast when the applied schema is not the one this binary expects.
    ///
    /// Deployments that must not migrate on start (for example a serverless
    /// platform where every cold start would race the same upgrade) run this
    /// instead of [`Database::migrate`]. It deliberately does not upgrade: a
    /// mismatch is an operator error and must surface as one.
    pub async fn verify_schema_current(&self) -> AppResult<()> {
        let expected = current_schema_version();

        // A database that never ran migrations has no bookkeeping table at all,
        // so check for it first: querying it directly would surface a raw
        // "relation does not exist" instead of an actionable operator message.
        let tracked: bool =
            sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
                .fetch_one(&self.pool)
                .await
                .map_err(|error| AppError::unavailable("postgres schema", error.to_string()))?;
        if !tracked {
            return Err(no_applied_migrations(expected));
        }

        let applied: Option<i64> =
            sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| AppError::unavailable("postgres schema", error.to_string()))?
                .flatten();

        match applied {
            Some(version) if version == expected => Ok(()),
            Some(version) => Err(AppError::Configuration(format!(
                "database schema is at migration {version} but this binary expects {expected}; \
                 run `blinko-native migrate` against this database before starting the server"
            ))),
            None => Err(no_applied_migrations(expected)),
        }
    }

    pub fn maintenance(&self) -> &crate::maintenance::Maintenance {
        &self.maintenance
    }

    #[must_use]
    pub const fn pool(&self) -> &PgPool {
        &self.pool
    }
}

pub fn validate_backup_migrations(values: &[serde_json::Value]) -> AppResult<()> {
    let embedded: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .collect();
    if values.is_empty()
        || values.len() > embedded.len()
        || values.iter().zip(embedded).any(|(value, migration)| {
            value["version"].as_i64() != Some(migration.version)
                || value["checksum"].as_str() != Some(&hex::encode(&migration.checksum))
        })
    {
        return Err(AppError::InvalidInput(
            "backup migration checksums differ from this binary".into(),
        ));
    }
    Ok(())
}

pub fn current_schema_version() -> i64 {
    MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .map(|m| m.version)
        .max()
        .unwrap_or(0)
}

fn no_applied_migrations(expected: i64) -> AppError {
    AppError::Configuration(format!(
        "database has no applied migrations; run `blinko-native migrate` \
         before starting the server (expected migration {expected})"
    ))
}

/// Prisma maintains @updatedAt in its client and leaves no SQL default.
/// Add defaults for Native inserts without changing existing row values or
/// immutable migration checksums (migration 21 also inserts default fonts).
async fn prepare_legacy_schema(pool: &PgPool) -> AppResult<()> {
    let failure =
        || AppError::unavailable("postgres migrations", "legacy default preflight failed");
    let mut tx = pool.begin().await.map_err(|_| failure())?;
    let tables: Vec<String> = sqlx::query_scalar("SELECT table_name FROM information_schema.columns WHERE table_schema='public' AND column_name='updatedAt' AND column_default IS NULL AND data_type IN ('timestamp with time zone','timestamp without time zone')")
        .fetch_all(&mut *tx).await.map_err(|_| failure())?;
    for table in tables {
        if ![
            "accounts",
            "attachments",
            "notes",
            "comments",
            "tag",
            "follows",
            "notifications",
            "cache",
            "plugin",
            "conversation",
            "message",
            "noteInternalShare",
            "session",
            "aiProviders",
            "aiModels",
            "aiScheduledTask",
            "mcpServers",
            "fonts",
        ]
        .contains(&table.as_str())
        {
            continue;
        }
        let sql = format!(
            "ALTER TABLE \"{}\" ALTER COLUMN \"updatedAt\" SET DEFAULT now()",
            table.replace('"', "\"\"")
        );
        sqlx::query(&sql)
            .execute(&mut *tx)
            .await
            .map_err(|_| failure())?;
    }
    tx.commit().await.map_err(|_| failure())
}

pub async fn migrate_pool(pool: &sqlx::PgPool) -> AppResult<()> {
    prepare_legacy_schema(pool).await?;
    MIGRATOR
        .run(pool)
        .await
        .map_err(|_| AppError::unavailable("postgres migrations", "migration failed"))
}

/// Parse the version out of sqlx's "database is ahead of this binary" error.
///
/// Kept separate from the error mapping so the parsing is testable: getting it
/// wrong would silently downgrade a real migration failure to a generic message.
fn migration_ahead_version(raw: &str) -> Option<i64> {
    if !raw.contains("was previously applied") {
        return None;
    }
    raw.strip_prefix("migration ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_a_database_that_is_ahead_of_the_binary() {
        assert_eq!(
            migration_ahead_version(
                "migration 34 was previously applied but is missing in the resolved migrations"
            ),
            Some(34)
        );
    }

    #[test]
    fn ignores_unrelated_migration_errors() {
        for message in [
            "error returned from database: relation \"ai_agent_answers\" already exists",
            "while executing migration 33: some failure",
            "migration 34 could not be applied",
            "",
        ] {
            assert_eq!(
                migration_ahead_version(message),
                None,
                "must not be treated as a version skew: {message}"
            );
        }
    }

    #[test]
    fn current_schema_version_matches_the_newest_migration_file() {
        // Guards against the embedded set quietly drifting from the directory.
        let newest =
            std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
                .expect("migrations directory is present")
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    name.split('_').next()?.parse::<i64>().ok()
                })
                .max()
                .expect("at least one migration exists");
        assert_eq!(current_schema_version(), newest);
    }
}
