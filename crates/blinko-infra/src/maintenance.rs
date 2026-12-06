//! Cross-process writer barrier. Transactions own advisory locks, so crashes
//! cannot leave session locks on pooled connections.
use blinko_core::{AppError, AppResult};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use std::time::Duration;
pub const LOCK_KEY: i64 = 0x424c494e4b4f5038;
pub type Guard = Transaction<'static, Postgres>;
#[derive(Clone, Debug)]
pub struct Maintenance {
    pool: PgPool,
}
impl Maintenance {
    pub fn new(pool: &PgPool) -> Self {
        Self {
            pool: PgPoolOptions::new()
                .max_connections(4)
                .acquire_timeout(Duration::from_secs(3))
                .connect_lazy_with((*pool.connect_options()).clone()),
        }
    }
    pub async fn shared(&self) -> AppResult<Guard> {
        let mut tx = self.pool.begin().await.map_err(connection_error)?;
        if !shared_transaction(&mut tx).await? {
            return Err(paused());
        }
        Ok(tx)
    }
    pub async fn exclusive(&self) -> AppResult<Guard> {
        let mut tx = self.pool.begin().await.map_err(connection_error)?;
        tokio::time::timeout(
            Duration::from_secs(600),
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(LOCK_KEY)
                .execute(&mut *tx),
        )
        .await
        .map_err(|_| {
            AppError::unavailable("maintenance", "timed out acquiring the exclusive barrier")
        })?
        .map_err(connection_error)?;
        Ok(tx)
    }
}
pub fn paused() -> AppError {
    AppError::unavailable(
        "maintenance",
        "writes are paused for maintenance; retry later",
    )
}

/// A failed connection is *not* a maintenance pause.
///
/// Reporting pool exhaustion as "writes are paused for maintenance" hides the real
/// cause and sends operators to look for a backup job that is not running. This
/// actually happened on a serverless deployment: many concurrent cold starts
/// exhausted the connection limit, every instance logged "writes are paused", and
/// the real problem was invisible.
fn connection_error(error: sqlx::Error) -> AppError {
    AppError::unavailable(
        "postgres",
        format!("could not acquire a maintenance-barrier connection: {error}"),
    )
}
pub async fn shared_transaction(tx: &mut Transaction<'_, Postgres>) -> AppResult<bool> {
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1)")
        .bind(LOCK_KEY)
        .fetch_one(&mut **tx)
        .await
        .map_err(connection_error)?;
    if !locked {
        return Ok(false);
    }
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public.maintenance_state') IS NOT NULL")
            .fetch_one(&mut **tx)
            .await
            .map_err(connection_error)?;
    if !exists {
        return Ok(true);
    }
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM maintenance_state WHERE owner_token IS NOT NULL AND expires_at>now())").fetch_one(&mut **tx).await.map_err(connection_error)?;
    Ok(!active)
}
