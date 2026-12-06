//! Backend-neutral writer barrier.
//!
//! PostgreSQL enforces the barrier with transaction-scoped advisory locks, so a
//! crash cannot leak a session lock. SQLite has a single writer and will enforce
//! the same *semantics* with an in-process guard plus `maintenance_state`; neither
//! detail belongs in the runtime, hence this trait.
use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use sqlx::{PgPool, Postgres, Transaction};

use crate::maintenance::Maintenance;

/// Held for the duration of a unit of work. Dropping it releases the barrier.
pub trait BarrierGuard: Send + Sync {}

#[async_trait]
pub trait WriteBarrier: Send + Sync + std::fmt::Debug {
    /// `Ok(None)` means "writes are paused, retry later" — not a failure.
    async fn enter_shared(&self) -> AppResult<Option<Box<dyn BarrierGuard>>>;

    /// Blocks until every shared guard has drained.
    async fn enter_exclusive(&self) -> AppResult<Box<dyn BarrierGuard>>;

    /// Cheap non-blocking probe used by health/status surfaces.
    async fn is_paused(&self) -> AppResult<bool>;
}

struct PostgresBarrierGuard {
    // Rolled back on drop, which releases the advisory lock.
    _tx: Transaction<'static, Postgres>,
}

impl BarrierGuard for PostgresBarrierGuard {}

#[derive(Clone, Debug)]
pub struct PostgresWriteBarrier {
    maintenance: Maintenance,
    pool: PgPool,
}

impl PostgresWriteBarrier {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self {
            maintenance: Maintenance::new(&pool),
            pool,
        }
    }

    #[must_use]
    pub fn maintenance(&self) -> &Maintenance {
        &self.maintenance
    }
}

#[async_trait]
impl WriteBarrier for PostgresWriteBarrier {
    async fn enter_shared(&self) -> AppResult<Option<Box<dyn BarrierGuard>>> {
        // `Maintenance::shared` reports both "paused" and "pool unavailable" with
        // the same paused error; collapsing them to `None` preserves the existing
        // behavior exactly while letting the caller choose its own response.
        match self.maintenance.shared().await {
            Ok(tx) => Ok(Some(Box::new(PostgresBarrierGuard { _tx: tx }))),
            Err(_) => Ok(None),
        }
    }

    async fn enter_exclusive(&self) -> AppResult<Box<dyn BarrierGuard>> {
        let tx = self.maintenance.exclusive().await?;
        Ok(Box::new(PostgresBarrierGuard { _tx: tx }))
    }

    async fn is_paused(&self) -> AppResult<bool> {
        // `maintenance_state` may not exist yet on a brand-new database. Table
        // names are resolved at parse time, so this must be two statements rather
        // than a single `CASE` (which cannot short-circuit the missing relation).
        let present: bool =
            sqlx::query_scalar("SELECT to_regclass('public.maintenance_state') IS NOT NULL")
                .fetch_one(&self.pool)
                .await
                .map_err(|error| AppError::unavailable("maintenance", error.to_string()))?;
        if !present {
            return Ok(false);
        }

        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM maintenance_state \
             WHERE owner_token IS NOT NULL AND expires_at > now())",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("maintenance", error.to_string()))?;
        Ok(active)
    }
}
