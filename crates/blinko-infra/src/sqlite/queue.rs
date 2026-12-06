//! SQLite implementation of the backend-neutral job queue and write barrier.
//!
//! The execution policy (lease, heartbeat, fencing, settlement, backoff) lives in
//! `worker::{worker_tick_with, run_worker_with}` and is shared with PostgreSQL;
//! this module only supplies the four statements that policy needs. A second copy
//! of the policy would drift, and a drift in *settlement* is invisible until
//! something is processed twice.
//!
//! ## What SQLite cannot do, and what replaces it
//!
//! - **`FOR UPDATE SKIP LOCKED`** does not exist. SQLite serialises writers anyway,
//!   so a single `UPDATE ... WHERE id = (SELECT ... LIMIT 1) RETURNING ...` is
//!   atomic: the subquery and the update cannot interleave with another writer.
//! - **`now() + $n * interval '1 millisecond'`** does not exist either, and text
//!   timestamps would make lease comparison a string comparison. Both sides are
//!   integer epoch milliseconds here, so `lease_expires_at > ?` is an integer
//!   comparison with no format to get wrong.
//! - **`attempts = $7 AND max_attempts = $8`** is kept verbatim in the settlement
//!   statements. It is what makes settlement a compare-and-set: a worker whose
//!   lease was already reclaimed cannot settle under the new owner's attempt count.

use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use sqlx::{Row, Sqlite, SqlitePool};
use std::time::Duration;
use uuid::Uuid;

use crate::{
    barrier::{BarrierGuard, WriteBarrier},
    jobs::{ClaimedJob, JobDisposition, JobLease, RetryPolicy},
    queue::JobQueue,
};

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite job queue", error.to_string())
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn duration_millis(duration: Duration, label: &str) -> AppResult<i64> {
    let millis = i64::try_from(duration.as_millis())
        .map_err(|_| AppError::InvalidInput(format!("{label} is too large")))?;
    if millis <= 0 {
        return Err(AppError::InvalidInput(format!(
            "{label} must be greater than zero"
        )));
    }
    Ok(millis)
}

/// Renders `?,?,?` for an `IN (...)` list. SQLite has no array binding, and
/// building the list by hand is the only way to keep the statement one statement.
fn placeholders(count: usize) -> String {
    let mut text = String::with_capacity(count * 2);
    for index in 0..count {
        if index > 0 {
            text.push(',');
        }
        text.push('?');
    }
    text
}

#[derive(Clone, Debug)]
pub struct SqliteJobQueue {
    pub pool: SqlitePool,
}

impl SqliteJobQueue {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl JobQueue for SqliteJobQueue {
    async fn recover_expired_final_attempts(&self, kinds: &[String]) -> AppResult<u64> {
        if kinds.is_empty() {
            return Ok(0);
        }
        let now = now_millis();
        let sql = format!(
            r#"UPDATE "jobs"
                  SET "state"='dead', "lock_token"=NULL, "locked_at"=NULL,
                      "lease_expires_at"=NULL,
                      "last_error"='lease expired after final attempt',
                      "updated_at"=?
                WHERE "state"='running'
                  AND "lease_expires_at"<=?
                  AND "attempts">="max_attempts"
                  AND "kind" IN ({})"#,
            placeholders(kinds.len())
        );
        let mut query = sqlx::query::<Sqlite>(&sql).bind(now).bind(now);
        for kind in kinds {
            query = query.bind(kind);
        }
        let result = query.execute(&self.pool).await.map_err(db)?;
        Ok(result.rows_affected())
    }

    async fn claim_next(
        &self,
        kinds: &[String],
        lease_duration: Duration,
    ) -> AppResult<Option<ClaimedJob>> {
        if kinds.is_empty() {
            return Ok(None);
        }
        let lease_millis = duration_millis(lease_duration, "lease duration")?;
        let now = now_millis();
        let lease_deadline = now.saturating_add(lease_millis);
        let lock_token = Uuid::new_v4();

        // Ordering matches PostgreSQL: due pending jobs first (by availability),
        // then expired running jobs (by deadline), ties broken by id.
        let sql = format!(
            r#"UPDATE "jobs"
                  SET "state"='running',
                      "attempts"="attempts"+1,
                      "locked_at"=?,
                      "lock_token"=?,
                      "lease_expires_at"=?,
                      "lease_generation"="lease_generation"+1,
                      "updated_at"=?
                WHERE "id" = (
                        SELECT "id" FROM "jobs"
                         WHERE "kind" IN ({})
                           AND (
                                 ("state"='pending' AND "available_at"<=?)
                                 OR ("state"='running'
                                     AND "lease_expires_at"<=?
                                     AND "attempts"<"max_attempts")
                               )
                         ORDER BY CASE WHEN "state"='pending'
                                       THEN "available_at"
                                       ELSE "lease_expires_at" END ASC,
                                  "id" ASC
                         LIMIT 1
                      )
                RETURNING "id","kind","payload","payload_version","attempts",
                          "max_attempts","lock_token","lease_generation",
                          "lease_expires_at""#,
            placeholders(kinds.len())
        );

        let mut query = sqlx::query::<Sqlite>(&sql)
            .bind(now)
            .bind(lock_token.to_string())
            .bind(lease_deadline)
            .bind(now);
        for kind in kinds {
            query = query.bind(kind);
        }
        let row = query
            .bind(now)
            .bind(now)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;

        let Some(row) = row else {
            return Ok(None);
        };
        let token: String = row.try_get("lock_token").map_err(db)?;
        let payload: String = row.try_get("payload").map_err(db)?;
        Ok(Some(ClaimedJob {
            id: row.try_get("id").map_err(db)?,
            kind: row.try_get("kind").map_err(db)?,
            payload: serde_json::from_str(&payload).map_err(|error| {
                AppError::unavailable("sqlite job queue", format!("invalid job payload: {error}"))
            })?,
            payload_version: row.try_get("payload_version").map_err(db)?,
            attempts: row.try_get("attempts").map_err(db)?,
            max_attempts: row.try_get("max_attempts").map_err(db)?,
            lock_token: Uuid::parse_str(&token).map_err(|error| {
                AppError::unavailable("sqlite job queue", format!("invalid lock token: {error}"))
            })?,
            lease_generation: row.try_get("lease_generation").map_err(db)?,
            lease_expires_at_millis: row.try_get("lease_expires_at").map_err(db)?,
        }))
    }

    async fn heartbeat(&self, lease: JobLease, lease_duration: Duration) -> AppResult<bool> {
        let lease_millis = duration_millis(lease_duration, "lease duration")?;
        let now = now_millis();
        let result = sqlx::query::<Sqlite>(
            r#"UPDATE "jobs"
                  SET "lease_expires_at"=?, "updated_at"=?
                WHERE "id"=?
                  AND "state"='running'
                  AND "lock_token"=?
                  AND "lease_generation"=?
                  AND "lease_expires_at">?"#,
        )
        .bind(now.saturating_add(lease_millis))
        .bind(now)
        .bind(lease.job_id)
        .bind(lease.lock_token.to_string())
        .bind(lease.lease_generation)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected() == 1)
    }

    async fn mark_succeeded(&self, lease: JobLease) -> AppResult<bool> {
        let now = now_millis();
        let result = sqlx::query::<Sqlite>(
            r#"UPDATE "jobs"
                  SET "state"='succeeded', "lock_token"=NULL, "locked_at"=NULL,
                      "lease_expires_at"=NULL, "last_error"=NULL, "updated_at"=?
                WHERE "id"=?
                  AND "state"='running'
                  AND "lock_token"=?
                  AND "lease_generation"=?
                  AND "lease_expires_at">?"#,
        )
        .bind(now)
        .bind(lease.job_id)
        .bind(lease.lock_token.to_string())
        .bind(lease.lease_generation)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected() == 1)
    }

    async fn retry_or_dead_letter(
        &self,
        job: &ClaimedJob,
        error: &str,
        policy: RetryPolicy,
    ) -> AppResult<Option<JobDisposition>> {
        let disposition = if job.attempts >= job.max_attempts {
            JobDisposition::Dead
        } else {
            JobDisposition::Pending
        };
        let now = now_millis();
        let available_at = match disposition {
            JobDisposition::Pending => {
                let delay = duration_millis(policy.delay_for(job.id, job.attempts), "retry delay")?;
                now.saturating_add(delay)
            }
            // A dead job keeps its old availability: it is not claimable anyway,
            // and rewriting it would lose the last moment it was viable.
            JobDisposition::Dead => job.lease_expires_at_millis,
        };
        let state = match disposition {
            JobDisposition::Pending => "pending",
            JobDisposition::Dead => "dead",
        };

        let result = sqlx::query::<Sqlite>(
            r#"UPDATE "jobs"
                  SET "state"=?,
                      "available_at"=?,
                      "lock_token"=NULL,
                      "locked_at"=NULL,
                      "lease_expires_at"=NULL,
                      "last_error"=?,
                      "updated_at"=?
                WHERE "id"=?
                  AND "state"='running'
                  AND "lock_token"=?
                  AND "lease_generation"=?
                  AND "attempts"=?
                  AND "max_attempts"=?
                  AND "lease_expires_at">?"#,
        )
        .bind(state)
        .bind(available_at)
        .bind(error)
        .bind(now)
        .bind(job.id)
        .bind(job.lock_token.to_string())
        .bind(job.lease_generation)
        .bind(job.attempts)
        .bind(job.max_attempts)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(db)?;

        if result.rows_affected() == 1 {
            Ok(Some(disposition))
        } else {
            Ok(None)
        }
    }
}

struct SqliteBarrierGuard;

impl BarrierGuard for SqliteBarrierGuard {}

/// Pass-through write barrier for the local backend.
///
/// PostgreSQL's barrier exists so a migration can pause every writer while it
/// swaps a generation; the pause is visible to other *processes* through advisory
/// locks. A local SQLite database has one writer inside one process, and
/// maintenance is a stop-the-world action there, so there is nothing to signal.
/// The port is implemented rather than emulated: refusing writes that nothing is
/// pausing would only produce a failure mode that cannot happen.
#[derive(Clone, Debug, Default)]
pub struct SqliteWriteBarrier;

impl SqliteWriteBarrier {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl WriteBarrier for SqliteWriteBarrier {
    async fn enter_shared(&self) -> AppResult<Option<Box<dyn BarrierGuard>>> {
        Ok(Some(Box::new(SqliteBarrierGuard)))
    }

    async fn enter_exclusive(&self) -> AppResult<Box<dyn BarrierGuard>> {
        Ok(Box::new(SqliteBarrierGuard))
    }

    async fn is_paused(&self) -> AppResult<bool> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::schema;

    pub(crate) async fn pool() -> SqlitePool {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in schema::QUEUE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        pool
    }

    async fn insert_job(pool: &SqlitePool, kind: &str, available_at: i64, max: i32) -> i64 {
        sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "jobs"("kind","payload","max_attempts","available_at","created_at","updated_at")
               VALUES(?,'{"note_id":1}',?,?,?,?) RETURNING "id""#,
        )
        .bind(kind)
        .bind(max)
        .bind(available_at)
        .bind(available_at)
        .bind(available_at)
        .fetch_one(pool)
        .await
        .expect("job inserts")
    }

    async fn state_of(pool: &SqlitePool, id: i64) -> (String, i32, Option<String>) {
        let row = sqlx::query::<Sqlite>(
            r#"SELECT "state","attempts","last_error" FROM "jobs" WHERE "id"=?"#,
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("job exists");
        (row.get("state"), row.get("attempts"), row.get("last_error"))
    }

    fn kinds(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[tokio::test]
    async fn claims_the_due_job_and_increments_its_attempt() {
        let queue = SqliteJobQueue::new(pool().await);
        let due = insert_job(&queue.pool, "embedding.upsert", now_millis() - 1000, 5).await;
        let later = insert_job(&queue.pool, "embedding.upsert", now_millis() + 60_000, 5).await;

        let claimed = queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
            .await
            .expect("claim")
            .expect("one job is due");

        assert_eq!(claimed.id, due);
        assert_eq!(claimed.attempts, 1);
        assert_eq!(claimed.lease_generation, 1);
        assert_eq!(state_of(&queue.pool, due).await.0, "running");
        // The future job is untouched.
        assert_eq!(state_of(&queue.pool, later).await.0, "pending");
    }

    #[tokio::test]
    async fn ignores_other_kinds_and_empty_kind_lists() {
        let queue = SqliteJobQueue::new(pool().await);
        insert_job(&queue.pool, "backup.create", now_millis() - 1000, 5).await;

        assert!(
            queue
                .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
                .await
                .expect("claim")
                .is_none()
        );
        assert!(
            queue
                .claim_next(&[], Duration::from_secs(30))
                .await
                .expect("claim")
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_second_claim_does_not_steal_a_live_lease() {
        let queue = SqliteJobQueue::new(pool().await);
        insert_job(&queue.pool, "embedding.upsert", now_millis() - 1000, 5).await;

        let first = queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
            .await
            .expect("claim")
            .expect("claimed");
        assert!(
            queue
                .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
                .await
                .expect("claim")
                .is_none()
        );

        // Only after the lease expires may it be taken over - with a new token and
        // generation, which fences the original owner.
        sqlx::query::<Sqlite>(r#"UPDATE "jobs" SET "lease_expires_at"=? WHERE "id"=?"#)
            .bind(now_millis() - 1)
            .bind(first.id)
            .execute(&queue.pool)
            .await
            .expect("expire lease");

        let second = queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
            .await
            .expect("claim")
            .expect("expired lease is reclaimable");
        assert_eq!(second.id, first.id);
        assert_eq!(second.lease_generation, first.lease_generation + 1);
        assert_ne!(second.lock_token, first.lock_token);
    }

    #[tokio::test]
    async fn heartbeat_extends_the_lease_and_fences_the_previous_generation() {
        let queue = SqliteJobQueue::new(pool().await);
        insert_job(&queue.pool, "embedding.upsert", now_millis() - 1000, 5).await;
        let job = queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(1))
            .await
            .expect("claim")
            .expect("claimed");

        assert!(
            queue
                .heartbeat(job.lease(), Duration::from_secs(60))
                .await
                .expect("heartbeat")
        );
        let extended: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT "lease_expires_at" FROM "jobs" WHERE "id"=?"#,
        )
        .bind(job.id)
        .fetch_one(&queue.pool)
        .await
        .expect("lease read");
        assert!(extended > job.lease_expires_at_millis);

        // Same job, stale generation: settlement must be refused.
        let stale = JobLease {
            job_id: job.id,
            lock_token: job.lock_token,
            lease_generation: job.lease_generation - 1,
        };
        assert!(!queue.mark_succeeded(stale).await.expect("settle"));
        assert_eq!(state_of(&queue.pool, job.id).await.0, "running");
    }

    #[tokio::test]
    async fn a_failed_attempt_is_requeued_with_backoff_then_dead_lettered() {
        let queue = SqliteJobQueue::new(pool().await);
        let id = insert_job(&queue.pool, "embedding.upsert", now_millis() - 1000, 2).await;
        let policy = RetryPolicy {
            base_delay: Duration::from_millis(50),
            max_delay: Duration::from_secs(1),
        };

        let first = queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
            .await
            .expect("claim")
            .expect("claimed");
        assert_eq!(
            queue
                .retry_or_dead_letter(&first, "boom", policy)
                .await
                .expect("retry"),
            Some(JobDisposition::Pending)
        );
        let (state, attempts, last_error) = state_of(&queue.pool, id).await;
        assert_eq!(state, "pending");
        assert_eq!(attempts, 1);
        assert_eq!(last_error.as_deref(), Some("boom"));

        // Backoff is in the future, so an immediate claim finds nothing.
        assert!(
            queue
                .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
                .await
                .expect("claim")
                .is_none()
        );

        // Make it due again; the second attempt exhausts `max_attempts`.
        sqlx::query::<Sqlite>(r#"UPDATE "jobs" SET "available_at"=? WHERE "id"=?"#)
            .bind(now_millis() - 1)
            .bind(id)
            .execute(&queue.pool)
            .await
            .expect("make due");
        let second = queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
            .await
            .expect("claim")
            .expect("claimed");
        assert_eq!(second.attempts, 2);
        assert_eq!(
            queue
                .retry_or_dead_letter(&second, "boom again", policy)
                .await
                .expect("retry"),
            Some(JobDisposition::Dead)
        );
        assert_eq!(state_of(&queue.pool, id).await.0, "dead");
    }

    #[tokio::test]
    async fn settlement_after_the_lease_expired_is_refused() {
        let queue = SqliteJobQueue::new(pool().await);
        let id = insert_job(&queue.pool, "embedding.upsert", now_millis() - 1000, 5).await;
        let job = queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(30))
            .await
            .expect("claim")
            .expect("claimed");

        sqlx::query::<Sqlite>(r#"UPDATE "jobs" SET "lease_expires_at"=? WHERE "id"=?"#)
            .bind(now_millis() - 1)
            .bind(id)
            .execute(&queue.pool)
            .await
            .expect("expire lease");

        assert!(!queue.mark_succeeded(job.lease()).await.expect("settle"));
        assert_eq!(state_of(&queue.pool, id).await.0, "running");
    }

    #[tokio::test]
    async fn an_expired_final_attempt_is_recovered_as_dead() {
        let queue = SqliteJobQueue::new(pool().await);
        // Two attempts allowed: the first claim leaves one, so recovery must not
        // touch it yet.
        let id = insert_job(&queue.pool, "embedding.upsert", now_millis() - 1000, 2).await;
        queue
            .claim_next(&kinds(&["embedding.upsert"]), Duration::from_secs(1))
            .await
            .expect("claim")
            .expect("claimed");
        sqlx::query::<Sqlite>(r#"UPDATE "jobs" SET "lease_expires_at"=? WHERE "id"=?"#)
            .bind(now_millis() - 1)
            .bind(id)
            .execute(&queue.pool)
            .await
            .expect("expire lease");

        // A job with attempts left is reclaimable, so nothing is recovered.
        assert_eq!(
            queue
                .recover_expired_final_attempts(&kinds(&["embedding.upsert"]))
                .await
                .expect("recover"),
            0
        );

        // Once every attempt is spent, the expired lease becomes a dead letter
        // instead of a job that is never claimed again.
        sqlx::query::<Sqlite>(r#"UPDATE "jobs" SET "attempts"="max_attempts" WHERE "id"=?"#)
            .bind(id)
            .execute(&queue.pool)
            .await
            .expect("spend attempts");
        assert_eq!(
            queue
                .recover_expired_final_attempts(&kinds(&["embedding.upsert"]))
                .await
                .expect("recover"),
            1
        );
        let (state, _, last_error) = state_of(&queue.pool, id).await;
        assert_eq!(state, "dead");
        assert_eq!(
            last_error.as_deref(),
            Some("lease expired after final attempt")
        );
    }

    #[tokio::test]
    async fn the_barrier_never_pauses_local_writes() {
        let barrier = SqliteWriteBarrier::new();
        assert!(!barrier.is_paused().await.expect("probe"));
        assert!(barrier.enter_shared().await.expect("shared").is_some());
        // `enter_exclusive` cannot be refused; only the shared path can report a pause.
        let _guard = barrier.enter_exclusive().await.expect("exclusive");
    }
}
