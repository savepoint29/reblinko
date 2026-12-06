use std::time::Duration;

use blinko_contract::jobs::JobSpec;
use blinko_core::{AppError, AppResult};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use tokio::{sync::watch, time::sleep};

use crate::jobs::{EnqueueOptions, enqueue_job_with_options, recover_expired_final_attempts};

pub const SCHEDULER_ADVISORY_LOCK_KEY: i64 = 0x424c_494e_4b4f_5035;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerConfig {
    pub poll_interval: Duration,
    pub batch_size: i64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(1),
            batch_size: 100,
        }
    }
}

impl SchedulerConfig {
    pub fn validate(&self) -> AppResult<()> {
        if self.poll_interval.is_zero() {
            return Err(AppError::InvalidInput(
                "scheduler poll interval must be greater than zero".to_owned(),
            ));
        }
        if self.batch_size <= 0 {
            return Err(AppError::InvalidInput(
                "scheduler batch size must be greater than zero".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerTick {
    Standby,
    Leader {
        schedules_enqueued: u64,
        expired_jobs_dead: u64,
    },
}

#[derive(Debug, FromRow)]
struct DueSchedule {
    id: i64,
    job_kind: String,
    payload: Value,
    payload_version: i32,
    max_attempts: i32,
    interval_seconds: i64,
    due_token: i64,
}

pub async fn scheduler_tick(pool: &PgPool, config: SchedulerConfig) -> AppResult<SchedulerTick> {
    config.validate()?;

    let mut tx = pool
        .begin()
        .await
        .map_err(|error| db_error("begin scheduler transaction", error))?;

    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Ok(SchedulerTick::Standby);
    }

    let leader: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(SCHEDULER_ADVISORY_LOCK_KEY)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| db_error("acquire scheduler leadership", error))?;

    if !leader {
        tx.rollback()
            .await
            .map_err(|error| db_error("rollback standby scheduler", error))?;
        return Ok(SchedulerTick::Standby);
    }

    let expired_jobs_dead = recover_expired_final_attempts(&mut tx).await?;

    let due = sqlx::query_as::<_, DueSchedule>(
        r#"
        SELECT
            id,
            job_kind,
            payload,
            payload_version,
            max_attempts,
            interval_seconds,
            (EXTRACT(EPOCH FROM next_run_at) * 1000)::BIGINT AS due_token
        FROM job_schedules
        WHERE enabled = TRUE
          AND next_run_at <= now()
        ORDER BY next_run_at ASC, id ASC
        FOR UPDATE SKIP LOCKED
        LIMIT $1
        "#,
    )
    .bind(config.batch_size)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| db_error("select due schedules", error))?;

    for schedule in &due {
        enqueue_schedule(&mut tx, schedule).await?;
        advance_schedule(&mut tx, schedule).await?;
    }

    tx.commit()
        .await
        .map_err(|error| db_error("commit scheduler transaction", error))?;

    Ok(SchedulerTick::Leader {
        schedules_enqueued: due.len() as u64,
        expired_jobs_dead,
    })
}

async fn enqueue_schedule(
    tx: &mut Transaction<'_, Postgres>,
    schedule: &DueSchedule,
) -> AppResult<i64> {
    let job = JobSpec::new(&schedule.job_kind, schedule.payload.clone());
    let options = EnqueueOptions {
        payload_version: schedule.payload_version,
        max_attempts: schedule.max_attempts,
        idempotency_key: Some(format!("schedule:{}:{}", schedule.id, schedule.due_token)),
    };
    enqueue_job_with_options(tx, &job, &options).await
}

async fn advance_schedule(
    tx: &mut Transaction<'_, Postgres>,
    schedule: &DueSchedule,
) -> AppResult<()> {
    let result = sqlx::query(
        r#"
        UPDATE job_schedules
        SET
            last_enqueued_at = now(),
            next_run_at =
                to_timestamp($2::DOUBLE PRECISION / 1000.0)
                + (
                    (
                        FLOOR(
                            GREATEST(
                                0,
                                EXTRACT(
                                    EPOCH FROM (
                                        now() - to_timestamp($2::DOUBLE PRECISION / 1000.0)
                                    )
                                )
                            ) / $3::DOUBLE PRECISION
                        )::BIGINT + 1
                    ) * $3
                ) * interval '1 second',
            updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(schedule.id)
    .bind(schedule.due_token)
    .bind(schedule.interval_seconds)
    .execute(&mut **tx)
    .await
    .map_err(|error| db_error("advance schedule", error))?;

    if result.rows_affected() != 1 {
        return Err(AppError::unavailable(
            "postgres scheduler",
            "schedule row disappeared during locked advancement",
        ));
    }
    Ok(())
}

pub async fn run_scheduler(
    pool: PgPool,
    config: SchedulerConfig,
    mut shutdown: watch::Receiver<bool>,
) -> AppResult<()> {
    config.validate()?;

    loop {
        if *shutdown.borrow() {
            return Ok(());
        }

        match scheduler_tick(&pool, config).await {
            Ok(SchedulerTick::Standby) => {
                tracing::debug!("scheduler tick skipped; another scheduler holds leadership");
            }
            Ok(SchedulerTick::Leader {
                schedules_enqueued,
                expired_jobs_dead,
            }) => {
                tracing::debug!(
                    schedules_enqueued,
                    expired_jobs_dead,
                    "scheduler leader tick completed"
                );
            }
            Err(error) => {
                tracing::error!(%error, "scheduler tick failed");
            }
        }

        tokio::select! {
            _ = sleep(config.poll_interval) => {}
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
        }
    }
}

fn db_error(context: &'static str, error: sqlx::Error) -> AppError {
    AppError::unavailable(context, error.to_string())
}
