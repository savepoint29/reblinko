//! The engine this deployment runs on, resolved once at startup.
//!
//! `AppState` used to hold a PostgreSQL `Database` outright, which is what kept a
//! SQLite deployment from starting at all - every service was constructed from a
//! `PgPool`. This enum is resolved from `BLINKO_DATABASE_URL` at startup and hands out
//! engine-neutral things: port repositories, the JWT secret, and the router handle.
//!
//! Selection is by URL scheme only, so an existing PostgreSQL deployment keeps its
//! exact previous behaviour; nothing about the PostgreSQL path changes shape.
use blinko_core::AppResult;
use blinko_infra::{config::AppConfig, postgres::Database, sqlite::database::SqliteDatabase};
use sqlx::PgPool;

#[derive(Clone)]
pub enum RuntimeDatabase {
    Postgres(Database),
    Sqlite(SqliteDatabase),
}

impl RuntimeDatabase {
    /// Connects to whichever engine the configured URL names.
    ///
    /// A `sqlite:` (or `file:`) URL selects the embedded engine; everything else is
    /// handed to the PostgreSQL connector unchanged, including its error messages.
    pub async fn connect(config: &AppConfig) -> AppResult<Self> {
        let url = config.database_url.as_str();
        if url.starts_with("sqlite:") || url.starts_with("file:") {
            // Not `open`: that migrates. The migration policy is decided by the
            // caller so `BLINKO_MIGRATE=skip` is honoured on this engine too.
            Ok(Self::Sqlite(SqliteDatabase::open_unmigrated(url).await?))
        } else {
            Ok(Self::Postgres(Database::connect(config).await?))
        }
    }

    #[must_use]
    pub fn engine(&self) -> &'static str {
        match self {
            Self::Postgres(_) => "postgres",
            Self::Sqlite(_) => "sqlite",
        }
    }

    /// Applies pending migrations. The SQLite handle migrates when it opens, so this is
    /// only meaningful for PostgreSQL and is a no-op there by construction.
    pub async fn migrate(&self) -> AppResult<()> {
        match self {
            Self::Postgres(database) => database.migrate().await,
            Self::Sqlite(database) => database.migrate().await,
        }
    }

    /// Applies or verifies the schema, depending on the deployment's policy.
    ///
    /// PostgreSQL can run with migrations disabled and verify instead, which is how a
    /// platform that cold-starts many instances avoids racing an upgrade. The embedded
    /// engine migrates while opening, so there is nothing left to do here.
    pub async fn prepare_schema(&self, migrate: bool) -> AppResult<()> {
        match self {
            Self::Postgres(database) if migrate => database.migrate().await,
            Self::Postgres(database) => database.verify_schema_current().await,
            Self::Sqlite(database) if migrate => database.migrate().await,
            Self::Sqlite(database) => database.verify_current().await,
        }
    }

    /// The applied schema version, for the `migrate` subcommand's report.
    pub async fn schema_version(&self) -> AppResult<i64> {
        match self {
            Self::Postgres(_) => Ok(blinko_infra::postgres::current_schema_version()),
            Self::Sqlite(database) => database.schema_version().await,
        }
    }

    /// The router handle for engine-neutral routers.
    #[must_use]
    pub fn handle(&self) -> crate::DatabaseHandle {
        match self {
            Self::Postgres(database) => crate::DatabaseHandle::Postgres(database.pool().clone()),
            Self::Sqlite(database) => crate::DatabaseHandle::Sqlite(database.pool().clone()),
        }
    }

    /// The PostgreSQL pool, when this deployment has one.
    ///
    /// Routers that have no SQLite implementation are mounted only when this returns
    /// `Some`. Returning an `Option` rather than panicking is deliberate: a
    /// half-supported surface must be visibly absent, not crash at request time.
    #[must_use]
    pub fn postgres_pool(&self) -> Option<&PgPool> {
        match self {
            Self::Postgres(database) => Some(database.pool()),
            Self::Sqlite(_) => None,
        }
    }

    /// The embedded pool, when this deployment has one.
    #[must_use]
    pub fn sqlite_pool(&self) -> Option<&sqlx::SqlitePool> {
        match self {
            Self::Sqlite(database) => Some(database.pool()),
            Self::Postgres(_) => None,
        }
    }

    /// The complete port set for this engine.
    pub async fn repositories(&self) -> AppResult<blinko_infra::backend::Repositories> {
        match self {
            Self::Postgres(database) => {
                blinko_infra::backend::Backend::Postgres(database.pool().clone())
                    .repositories()
                    .await
            }
            Self::Sqlite(database) => database.repositories().await,
        }
    }

    /// A liveness probe for `/readyz`.
    pub async fn ready(&self) -> AppResult<()> {
        match self {
            Self::Postgres(database) => database.ready().await,
            Self::Sqlite(database) => sqlx::query::<sqlx::Sqlite>("SELECT 1")
                .execute(database.pool())
                .await
                .map(|_| ())
                .map_err(|error| blinko_core::AppError::unavailable("sqlite", error.to_string())),
        }
    }

    /// Takes the shared write gate for the duration of a request.
    ///
    /// Both engines pause writes during restore, but through different types, so the
    /// guard is boxed into one enum. `Ok(None)` means "writes are paused, retry later";
    /// it is not an error, and collapsing it into one would turn a temporary pause into
    /// a failure the caller cannot distinguish from a broken database.
    pub async fn enter_shared(&self) -> AppResult<Option<RequestGuard>> {
        match self {
            Self::Postgres(database) => Ok(Some(RequestGuard::Postgres(
                database.maintenance().shared().await?,
            ))),
            Self::Sqlite(database) => Ok(database
                .barrier()
                .enter_shared()
                .await?
                .map(RequestGuard::Sqlite)),
        }
    }

    /// The job queue for this engine.
    ///
    /// Both engines implement `JobQueue`, so the worker itself never learns which one
    /// it drains.
    #[must_use]
    pub fn job_queue(&self) -> std::sync::Arc<dyn blinko_infra::queue::JobQueue> {
        match self {
            Self::Postgres(database) => std::sync::Arc::new(
                blinko_infra::queue::PostgresJobQueue::new(database.pool().clone()),
            ),
            Self::Sqlite(database) => std::sync::Arc::new(
                blinko_infra::sqlite::queue::SqliteJobQueue::new(database.pool().clone()),
            ),
        }
    }

    /// The write gate the worker and the request path share, so a restore can drain
    /// both. Using a fresh barrier per call would silently give the worker its own
    /// gate and let it write during a restore.
    #[must_use]
    pub fn write_barrier(&self) -> std::sync::Arc<dyn blinko_infra::barrier::WriteBarrier> {
        match self {
            Self::Postgres(database) => std::sync::Arc::new(
                blinko_infra::barrier::PostgresWriteBarrier::new(database.pool().clone()),
            ),
            Self::Sqlite(database) => database.barrier(),
        }
    }

    /// Creates the default model catalog when none has been stored yet.
    pub async fn initialize_catalog(&self) -> AppResult<()> {
        match self {
            Self::Postgres(database) => {
                blinko_infra::ai::catalog::initialize(database.pool()).await
            }
            Self::Sqlite(database) => {
                blinko_infra::sqlite::catalog::initialize(database.pool()).await
            }
        }
    }

    /// The JWT signing secret, created on first use and persisted.
    ///
    /// Both engines keep it in their own `config` table, and that table is excluded from
    /// snapshot transfer precisely because it holds this secret.
    pub async fn jwt_secret(&self) -> AppResult<String> {
        match self {
            Self::Postgres(database) => {
                blinko_infra::auth::load_or_create_jwt_secret(database.pool()).await
            }
            Self::Sqlite(database) => {
                blinko_infra::sqlite::auth::load_or_create_jwt_secret(database.pool()).await
            }
        }
    }
}

/// Held for the duration of a request so a restore cannot start mid-write.
pub enum RequestGuard {
    Postgres(blinko_infra::maintenance::Guard),
    Sqlite(Box<dyn blinko_infra::barrier::BarrierGuard>),
}

impl std::fmt::Debug for RuntimeDatabase {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("RuntimeDatabase")
            .field(&self.engine())
            .finish()
    }
}
