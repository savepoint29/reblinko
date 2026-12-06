//! Backend-neutral durable job queue contract.
//!
//! The worker and scheduler only ever need to claim, renew and settle a lease;
//! they never enlist in a caller transaction. That keeps this contract small and
//! object-safe. Enqueueing that must commit atomically with a business write stays
//! inside each backend's repository implementation (see
//! `docs/architecture/MULTI_DATABASE.md` §3.3), so no `enqueue_in_tx` appears here.
use std::time::Duration;

use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use sqlx::PgPool;

use crate::jobs::{
    ClaimedJob, JobDisposition, JobLease, RetryPolicy, claim_next_job_for_kinds, heartbeat_job,
    mark_job_succeeded, recover_expired_final_attempts_for_supported_kinds,
    retry_or_dead_letter_job,
};

#[async_trait]
pub trait JobQueue: Send + Sync + std::fmt::Debug {
    /// Re-queue or dead-letter jobs whose last attempt expired without settlement.
    async fn recover_expired_final_attempts(&self, kinds: &[String]) -> AppResult<u64>;

    /// Atomically claim at most one due job, taking a fresh lease.
    async fn claim_next(
        &self,
        kinds: &[String],
        lease_duration: Duration,
    ) -> AppResult<Option<ClaimedJob>>;

    /// Extend a lease. `false` means the lease was fenced by another claimant.
    async fn heartbeat(&self, lease: JobLease, lease_duration: Duration) -> AppResult<bool>;

    /// Settle a lease as succeeded. `false` means the lease was fenced.
    async fn mark_succeeded(&self, lease: JobLease) -> AppResult<bool>;

    /// Settle a failed attempt. `None` means the lease was fenced.
    async fn retry_or_dead_letter(
        &self,
        job: &ClaimedJob,
        error: &str,
        policy: RetryPolicy,
    ) -> AppResult<Option<JobDisposition>>;
}

/// PostgreSQL queue. Mirrors the pre-existing SQL exactly; no behavior change.
#[derive(Clone, Debug)]
pub struct PostgresJobQueue {
    pool: PgPool,
}

impl PostgresJobQueue {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn connection(&self) -> AppResult<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        self.pool
            .acquire()
            .await
            .map_err(|error| AppError::unavailable("postgres job queue", error.to_string()))
    }
}

#[async_trait]
impl JobQueue for PostgresJobQueue {
    async fn recover_expired_final_attempts(&self, kinds: &[String]) -> AppResult<u64> {
        let mut connection = self.connection().await?;
        recover_expired_final_attempts_for_supported_kinds(&mut connection, kinds).await
    }

    async fn claim_next(
        &self,
        kinds: &[String],
        lease_duration: Duration,
    ) -> AppResult<Option<ClaimedJob>> {
        let mut connection = self.connection().await?;
        claim_next_job_for_kinds(&mut connection, lease_duration, kinds).await
    }

    async fn heartbeat(&self, lease: JobLease, lease_duration: Duration) -> AppResult<bool> {
        let mut connection = self.connection().await?;
        heartbeat_job(&mut connection, lease, lease_duration).await
    }

    async fn mark_succeeded(&self, lease: JobLease) -> AppResult<bool> {
        let mut connection = self.connection().await?;
        mark_job_succeeded(&mut connection, lease).await
    }

    async fn retry_or_dead_letter(
        &self,
        job: &ClaimedJob,
        error: &str,
        policy: RetryPolicy,
    ) -> AppResult<Option<JobDisposition>> {
        let mut connection = self.connection().await?;
        retry_or_dead_letter_job(&mut connection, job, error, policy).await
    }
}
