use std::time::Duration;

use blinko_contract::jobs::JobSpec;
use blinko_core::{AppError, AppResult};
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

pub const DEFAULT_PAYLOAD_VERSION: i32 = 1;
pub const DEFAULT_MAX_ATTEMPTS: i32 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnqueueOptions {
    pub payload_version: i32,
    pub max_attempts: i32,
    pub idempotency_key: Option<String>,
}

impl Default for EnqueueOptions {
    fn default() -> Self {
        Self {
            payload_version: DEFAULT_PAYLOAD_VERSION,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            idempotency_key: None,
        }
    }
}

impl EnqueueOptions {
    #[must_use]
    pub fn idempotent(key: impl Into<String>) -> Self {
        Self {
            idempotency_key: Some(key.into()),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClaimedJob {
    pub id: i64,
    pub kind: String,
    pub payload: Value,
    pub payload_version: i32,
    pub attempts: i32,
    pub max_attempts: i32,
    pub lock_token: Uuid,
    pub lease_generation: i64,
    pub lease_expires_at_millis: i64,
}

impl ClaimedJob {
    #[must_use]
    pub const fn lease(&self) -> JobLease {
        JobLease {
            job_id: self.id,
            lock_token: self.lock_token,
            lease_generation: self.lease_generation,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobLease {
    pub job_id: i64,
    pub lock_token: Uuid,
    pub lease_generation: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobDisposition {
    Pending,
    Dead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(15 * 60),
        }
    }
}

impl RetryPolicy {
    #[must_use]
    pub fn delay_for(&self, job_id: i64, attempt: i32) -> Duration {
        let exponent = u32::try_from(attempt.saturating_sub(1))
            .unwrap_or(0)
            .min(30);
        let multiplier = 1_u32.checked_shl(exponent).unwrap_or(u32::MAX);
        let exponential = self
            .base_delay
            .checked_mul(multiplier)
            .unwrap_or(self.max_delay)
            .min(self.max_delay);

        let jitter_window = exponential / 4;
        if jitter_window.is_zero() || exponential >= self.max_delay {
            return exponential.min(self.max_delay);
        }

        let window_ms = jitter_window.as_millis();
        let seed = u128::from(job_id.unsigned_abs())
            .wrapping_mul(0x9e37_79b9)
            .wrapping_add(u128::from(attempt.unsigned_abs()).wrapping_mul(0x85eb_ca6b));
        let jitter_ms = seed % (window_ms + 1);
        let jitter = Duration::from_millis(u64::try_from(jitter_ms).unwrap_or(u64::MAX));
        exponential.saturating_add(jitter).min(self.max_delay)
    }
}

pub async fn enqueue_job(connection: &mut PgConnection, job: &JobSpec) -> AppResult<i64> {
    enqueue_job_with_options(connection, job, &EnqueueOptions::default()).await
}

pub async fn enqueue_job_with_options(
    connection: &mut PgConnection,
    job: &JobSpec,
    options: &EnqueueOptions,
) -> AppResult<i64> {
    validate_enqueue_options(options)?;

    sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO jobs (
            kind,
            payload,
            payload_version,
            max_attempts,
            idempotency_key
        )
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (idempotency_key)
            WHERE idempotency_key IS NOT NULL
        DO UPDATE SET idempotency_key = EXCLUDED.idempotency_key
        RETURNING id
        "#,
    )
    .bind(&job.kind)
    .bind(&job.payload)
    .bind(options.payload_version)
    .bind(options.max_attempts)
    .bind(&options.idempotency_key)
    .fetch_one(connection)
    .await
    .map_err(db_error)
}

pub async fn claim_next_job(
    connection: &mut PgConnection,
    lease_duration: Duration,
) -> AppResult<Option<ClaimedJob>> {
    claim(connection, lease_duration, None).await
}

pub async fn claim_next_job_for_kinds(
    connection: &mut PgConnection,
    lease_duration: Duration,
    kinds: &[String],
) -> AppResult<Option<ClaimedJob>> {
    if kinds.is_empty() {
        return Ok(None);
    }
    claim(connection, lease_duration, Some(kinds)).await
}

async fn claim(
    connection: &mut PgConnection,
    lease_duration: Duration,
    kinds: Option<&[String]>,
) -> AppResult<Option<ClaimedJob>> {
    let lease_millis = duration_millis(lease_duration, "lease duration")?;
    if lease_millis <= 0 {
        return Err(AppError::InvalidInput(
            "lease duration must be greater than zero".to_owned(),
        ));
    }
    let lock_token = Uuid::new_v4();

    let row = if let Some(kinds) = kinds {
        sqlx::query_as::<_, ClaimedJobRow>(
            r#"
            WITH candidate AS (
                SELECT id
                FROM jobs
                WHERE kind = ANY($1)
                  AND (
                        (state = 'pending' AND available_at <= now())
                        OR (
                            state = 'running'
                            AND lease_expires_at <= now()
                            AND attempts < max_attempts
                        )
                      )
                ORDER BY
                    CASE
                        WHEN state = 'pending' THEN available_at
                        ELSE lease_expires_at
                    END ASC,
                    id ASC
                FOR UPDATE SKIP LOCKED
                LIMIT 1
            )
            UPDATE jobs AS j
            SET
                state = 'running',
                attempts = j.attempts + 1,
                locked_at = now(),
                lock_token = $2,
                lease_expires_at = now() + ($3 * interval '1 millisecond'),
                lease_generation = j.lease_generation + 1,
                updated_at = now()
            FROM candidate
            WHERE j.id = candidate.id
            RETURNING
                j.id,
                j.kind,
                j.payload,
                j.payload_version,
                j.attempts,
                j.max_attempts,
                j.lock_token,
                j.lease_generation,
                (EXTRACT(EPOCH FROM j.lease_expires_at) * 1000)::BIGINT
                    AS lease_expires_at_millis
            "#,
        )
        .bind(kinds)
        .bind(lock_token)
        .bind(lease_millis)
        .fetch_optional(connection)
        .await
    } else {
        sqlx::query_as::<_, ClaimedJobRow>(
            r#"
            WITH candidate AS (
                SELECT id
                FROM jobs
                WHERE
                    (state = 'pending' AND available_at <= now())
                    OR (
                        state = 'running'
                        AND lease_expires_at <= now()
                        AND attempts < max_attempts
                    )
                ORDER BY
                    CASE
                        WHEN state = 'pending' THEN available_at
                        ELSE lease_expires_at
                    END ASC,
                    id ASC
                FOR UPDATE SKIP LOCKED
                LIMIT 1
            )
            UPDATE jobs AS j
            SET
                state = 'running',
                attempts = j.attempts + 1,
                locked_at = now(),
                lock_token = $1,
                lease_expires_at = now() + ($2 * interval '1 millisecond'),
                lease_generation = j.lease_generation + 1,
                updated_at = now()
            FROM candidate
            WHERE j.id = candidate.id
            RETURNING
                j.id,
                j.kind,
                j.payload,
                j.payload_version,
                j.attempts,
                j.max_attempts,
                j.lock_token,
                j.lease_generation,
                (EXTRACT(EPOCH FROM j.lease_expires_at) * 1000)::BIGINT
                    AS lease_expires_at_millis
            "#,
        )
        .bind(lock_token)
        .bind(lease_millis)
        .fetch_optional(connection)
        .await
    }
    .map_err(db_error)?;

    Ok(row.map(Into::into))
}

pub async fn heartbeat_job(
    connection: &mut PgConnection,
    lease: JobLease,
    lease_duration: Duration,
) -> AppResult<bool> {
    let lease_millis = duration_millis(lease_duration, "lease duration")?;
    if lease_millis <= 0 {
        return Err(AppError::InvalidInput(
            "lease duration must be greater than zero".to_owned(),
        ));
    }

    let result = sqlx::query(
        r#"
        UPDATE jobs
        SET
            lease_expires_at = now() + ($4 * interval '1 millisecond'),
            updated_at = now()
        WHERE id = $1
          AND state = 'running'
          AND lock_token = $2
          AND lease_generation = $3
          AND lease_expires_at > now()
        "#,
    )
    .bind(lease.job_id)
    .bind(lease.lock_token)
    .bind(lease.lease_generation)
    .bind(lease_millis)
    .execute(connection)
    .await
    .map_err(db_error)?;

    Ok(result.rows_affected() == 1)
}

pub async fn mark_job_succeeded(connection: &mut PgConnection, lease: JobLease) -> AppResult<bool> {
    finish_job(connection, lease, "succeeded", None).await
}

pub async fn mark_job_dead(
    connection: &mut PgConnection,
    lease: JobLease,
    error: &str,
) -> AppResult<bool> {
    finish_job(connection, lease, "dead", Some(error)).await
}

async fn finish_job(
    connection: &mut PgConnection,
    lease: JobLease,
    state: &str,
    error: Option<&str>,
) -> AppResult<bool> {
    let result = sqlx::query(
        r#"
        UPDATE jobs
        SET
            state = $4,
            lock_token = NULL,
            locked_at = NULL,
            lease_expires_at = NULL,
            last_error = $5,
            updated_at = now()
        WHERE id = $1
          AND state = 'running'
          AND lock_token = $2
          AND lease_generation = $3
          AND lease_expires_at > now()
        "#,
    )
    .bind(lease.job_id)
    .bind(lease.lock_token)
    .bind(lease.lease_generation)
    .bind(state)
    .bind(error)
    .execute(connection)
    .await
    .map_err(db_error)?;

    Ok(result.rows_affected() == 1)
}

pub async fn retry_or_dead_letter_job(
    connection: &mut PgConnection,
    job: &ClaimedJob,
    error: &str,
    policy: RetryPolicy,
) -> AppResult<Option<JobDisposition>> {
    let disposition = if job.attempts >= job.max_attempts {
        JobDisposition::Dead
    } else {
        JobDisposition::Pending
    };
    let delay_millis = duration_millis(policy.delay_for(job.id, job.attempts), "retry delay")?;

    let state = match disposition {
        JobDisposition::Pending => "pending",
        JobDisposition::Dead => "dead",
    };

    let result = sqlx::query(
        r#"
        UPDATE jobs
        SET
            state = $4,
            available_at = CASE
                WHEN $4 = 'pending'
                    THEN now() + ($5 * interval '1 millisecond')
                ELSE available_at
            END,
            lock_token = NULL,
            locked_at = NULL,
            lease_expires_at = NULL,
            last_error = $6,
            updated_at = now()
        WHERE id = $1
          AND state = 'running'
          AND lock_token = $2
          AND lease_generation = $3
          AND attempts = $7
          AND max_attempts = $8
          AND lease_expires_at > now()
        "#,
    )
    .bind(job.id)
    .bind(job.lock_token)
    .bind(job.lease_generation)
    .bind(state)
    .bind(delay_millis)
    .bind(error)
    .bind(job.attempts)
    .bind(job.max_attempts)
    .execute(connection)
    .await
    .map_err(db_error)?;

    if result.rows_affected() == 1 {
        Ok(Some(disposition))
    } else {
        Ok(None)
    }
}

pub async fn recover_expired_final_attempts(connection: &mut PgConnection) -> AppResult<u64> {
    recover_expired_final_attempts_for_kinds(connection, None).await
}

pub async fn recover_expired_final_attempts_for_supported_kinds(
    connection: &mut PgConnection,
    kinds: &[String],
) -> AppResult<u64> {
    if kinds.is_empty() {
        return Ok(0);
    }
    recover_expired_final_attempts_for_kinds(connection, Some(kinds)).await
}

async fn recover_expired_final_attempts_for_kinds(
    connection: &mut PgConnection,
    kinds: Option<&[String]>,
) -> AppResult<u64> {
    let result = if let Some(kinds) = kinds {
        sqlx::query(
            r#"
            UPDATE jobs
            SET
                state = 'dead',
                lock_token = NULL,
                locked_at = NULL,
                lease_expires_at = NULL,
                last_error = 'lease expired after final attempt',
                updated_at = now()
            WHERE state = 'running'
              AND kind = ANY($1)
              AND lease_expires_at <= now()
              AND attempts >= max_attempts
            "#,
        )
        .bind(kinds)
        .execute(connection)
        .await
    } else {
        sqlx::query(
            r#"
            UPDATE jobs
            SET
                state = 'dead',
                lock_token = NULL,
                locked_at = NULL,
                lease_expires_at = NULL,
                last_error = 'lease expired after final attempt',
                updated_at = now()
            WHERE state = 'running'
              AND lease_expires_at <= now()
              AND attempts >= max_attempts
            "#,
        )
        .execute(connection)
        .await
    };

    result
        .map(|result| result.rows_affected())
        .map_err(db_error)
}

fn validate_enqueue_options(options: &EnqueueOptions) -> AppResult<()> {
    if options.payload_version <= 0 {
        return Err(AppError::InvalidInput(
            "job payload version must be greater than zero".to_owned(),
        ));
    }
    if options.max_attempts <= 0 {
        return Err(AppError::InvalidInput(
            "job max attempts must be greater than zero".to_owned(),
        ));
    }
    if options
        .idempotency_key
        .as_deref()
        .is_some_and(str::is_empty)
    {
        return Err(AppError::InvalidInput(
            "job idempotency key must not be empty".to_owned(),
        ));
    }
    Ok(())
}

fn duration_millis(duration: Duration, label: &str) -> AppResult<i64> {
    i64::try_from(duration.as_millis())
        .map_err(|_| AppError::InvalidInput(format!("{label} is too large")))
}

fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("postgres jobs", error.to_string())
}

#[derive(Debug, FromRow)]
struct ClaimedJobRow {
    id: i64,
    kind: String,
    payload: Value,
    payload_version: i32,
    attempts: i32,
    max_attempts: i32,
    lock_token: Uuid,
    lease_generation: i64,
    lease_expires_at_millis: i64,
}

impl From<ClaimedJobRow> for ClaimedJob {
    fn from(row: ClaimedJobRow) -> Self {
        Self {
            id: row.id,
            kind: row.kind,
            payload: row.payload,
            payload_version: row.payload_version,
            attempts: row.attempts,
            max_attempts: row.max_attempts,
            lock_token: row.lock_token,
            lease_generation: row.lease_generation,
            lease_expires_at_millis: row.lease_expires_at_millis,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RetryPolicy;
    use std::time::Duration;

    #[test]
    fn retry_delay_increases_and_is_bounded() {
        let policy = RetryPolicy {
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(10),
        };
        let first = policy.delay_for(42, 1);
        let second = policy.delay_for(42, 2);
        let later = policy.delay_for(42, 20);

        assert!(second >= first);
        assert!(later >= second);
        assert!(later <= policy.max_delay);
        assert_eq!(later, policy.max_delay);
        assert_eq!(first, policy.delay_for(42, 1));
    }
}

#[derive(Clone)]
pub struct StatusRepository(pub sqlx::PgPool);
#[async_trait::async_trait]
impl blinko_core::ports::job_status::JobStatusRepository for StatusRepository {
    async fn status(&self) -> AppResult<blinko_core::application::job_status::JobStatus> {
        use blinko_core::application::job_status::{JobStatus, JobSummary};
        // One statement gives counts and recent rows a common MVCC snapshot.
        let (counts, recent): (Value, Value) = sqlx::query_as("SELECT (SELECT COALESCE(jsonb_object_agg(state, count), '{}'::jsonb) FROM (SELECT state, count(*) AS count FROM jobs GROUP BY state) c), (SELECT COALESCE(jsonb_agg(to_jsonb(r) ORDER BY id DESC), '[]'::jsonb) FROM (SELECT id, kind, state, attempts FROM jobs ORDER BY id DESC LIMIT 100) r)")
            .fetch_one(&self.0).await.map_err(|_| blinko_core::AppError::Internal("could not load job status".into()))?;
        let counts = serde_json::from_value(counts)
            .map_err(|_| blinko_core::AppError::Internal("invalid job counts".into()))?;
        let recent: Vec<blinko_contract::jobs::JobSummaryResponse> = serde_json::from_value(recent)
            .map_err(|_| blinko_core::AppError::Internal("invalid job summary".into()))?;
        Ok(JobStatus {
            counts,
            recent: recent
                .into_iter()
                .map(|r| JobSummary {
                    id: r.id,
                    kind: r.kind,
                    state: r.state,
                    attempts: r.attempts,
                })
                .collect(),
        })
    }
}
