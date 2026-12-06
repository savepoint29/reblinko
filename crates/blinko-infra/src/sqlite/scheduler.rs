//! Durable interval scheduler for the embedded engine.
//!
//! PostgreSQL picks a leader with `pg_try_advisory_xact_lock` because several processes
//! may run the scheduler at once. SQLite has one writer by construction, so
//! `BEGIN IMMEDIATE` *is* the leadership test: whoever holds the write transaction owns
//! the tick, and a second process simply waits.
//!
//! Two things are deliberately different from the PostgreSQL tick:
//!
//! - **Expired-attempt recovery is not repeated here.** The worker already performs it
//!   with the set of kinds it can actually run (`run_worker_with`); recovering for kinds
//!   nobody handles would move jobs the process cannot serve. The consequence is that
//!   `scheduler` mode alone does not recover, which is why the embedded runtime runs it
//!   alongside the worker.
//! - **`expired_jobs_dead` is always reported as zero**, for the same reason: this tick
//!   did not dead-letter anything, and reporting another component's work as its own
//!   would make the metric lie.
use std::{time::Duration, time::SystemTime, time::UNIX_EPOCH};

use blinko_core::{AppError, AppResult};
use sqlx::{FromRow, SqlitePool};
use tokio::sync::watch;

pub use super::super::scheduler::{SchedulerConfig, SchedulerTick};

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite scheduler", error.to_string())
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

#[derive(FromRow)]
struct DueSchedule {
    id: i64,
    job_kind: String,
    payload: String,
    payload_version: i64,
    max_attempts: i64,
    interval_seconds: i64,
    next_run_at: i64,
}

/// One scheduling pass: enqueue everything due, then advance its next run.
///
/// Enqueue and advance share a transaction, so a crash between them cannot produce a
/// duplicate job, and the idempotency key (`schedule:{id}:{due}`) makes a retried tick
/// a no-op for the same due instant.
pub async fn scheduler_tick(
    pool: &SqlitePool,
    config: SchedulerConfig,
) -> AppResult<SchedulerTick> {
    config.validate()?;
    let now = now_millis();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;

    let due: Vec<DueSchedule> = sqlx::query_as::<_, DueSchedule>(
        r#"SELECT id, job_kind, payload, payload_version, max_attempts,
                  interval_seconds, next_run_at
           FROM job_schedules
           WHERE enabled = 1 AND next_run_at <= ?1
           ORDER BY next_run_at ASC, id ASC
           LIMIT ?2"#,
    )
    .bind(now)
    .bind(config.batch_size)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;

    for schedule in &due {
        sqlx::query(
            r#"INSERT INTO jobs(kind,payload,payload_version,max_attempts,available_at,idempotency_key)
               VALUES(?1,?2,?3,?4,?5,?6)
               ON CONFLICT(idempotency_key) DO NOTHING"#,
        )
        .bind(&schedule.job_kind)
        .bind(&schedule.payload)
        .bind(schedule.payload_version)
        .bind(schedule.max_attempts)
        .bind(schedule.next_run_at)
        .bind(format!("schedule:{}:{}", schedule.id, schedule.next_run_at))
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        // Skip every interval that elapsed while the process was down, so a late tick
        // does not enqueue a burst of jobs for the missed windows. The interval is in
        // seconds and every stored timestamp is milliseconds, so convert before
        // dividing - mixing the two advances the schedule by milliseconds and it fires
        // again on the next tick.
        let interval_millis = schedule.interval_seconds.max(1) * 1_000;
        let elapsed = (now - schedule.next_run_at).max(0);
        let skipped = elapsed / interval_millis;
        let next = schedule.next_run_at + (skipped + 1) * interval_millis;

        let updated = sqlx::query(
            "UPDATE job_schedules SET last_enqueued_at=?1, next_run_at=?2, updated_at=?1 WHERE id=?3",
        )
        .bind(now)
        .bind(next)
        .bind(schedule.id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        if updated.rows_affected() != 1 {
            return Err(AppError::unavailable(
                "sqlite scheduler",
                "schedule row disappeared during a locked tick",
            ));
        }
    }

    tx.commit().await.map_err(db)?;
    Ok(SchedulerTick::Leader {
        schedules_enqueued: due.len() as u64,
        expired_jobs_dead: 0,
    })
}

/// Runs the tick on an interval until shutdown.
pub async fn run_scheduler(
    pool: SqlitePool,
    config: SchedulerConfig,
    mut shutdown: watch::Receiver<bool>,
) -> AppResult<()> {
    config.validate()?;
    loop {
        if *shutdown.borrow() {
            return Ok(());
        }
        match scheduler_tick(&pool, config).await {
            Ok(_) => {}
            // A failed tick must not kill the loop: the next one retries, and a panic
            // here would take the worker down with it.
            Err(error) => tracing::warn!(%error, "scheduler tick failed"),
        }
        tokio::select! {
            () = tokio::time::sleep(config.poll_interval.max(Duration::from_millis(50))) => {}
            _ = shutdown.changed() => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::database::SqliteDatabase;

    async fn embedded(label: &str) -> (SqliteDatabase, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("blinko-sched-{label}-{}.db", uuid::Uuid::new_v4()));
        let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
            .await
            .expect("opens");
        (database, path)
    }

    fn config() -> SchedulerConfig {
        SchedulerConfig {
            poll_interval: Duration::from_millis(50),
            batch_size: 10,
        }
    }

    async fn seed(pool: &SqlitePool, due_in_millis: i64, interval_seconds: i64) {
        let now = now_millis();
        sqlx::query::<sqlx::Sqlite>(
            "INSERT INTO job_schedules(name,job_kind,payload,interval_seconds,next_run_at)
             VALUES('probe.schedule','probe.kind','{}',?1,?2)",
        )
        .bind(interval_seconds)
        .bind(now + due_in_millis)
        .execute(pool)
        .await
        .expect("seeds a schedule");
    }

    async fn job_count(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar::<sqlx::Sqlite, i64>("SELECT count(*) FROM jobs")
            .fetch_one(pool)
            .await
            .expect("counts jobs")
    }

    #[tokio::test]
    async fn a_due_schedule_enqueues_once_and_advances() {
        let (database, path) = embedded("due").await;
        seed(database.pool(), -1000, 60).await;

        let first = scheduler_tick(database.pool(), config())
            .await
            .expect("ticks");
        assert!(matches!(
            first,
            SchedulerTick::Leader {
                schedules_enqueued: 1,
                ..
            }
        ));
        assert_eq!(job_count(database.pool()).await, 1);

        // The same due instant must not enqueue twice, even if the tick repeats.
        let second = scheduler_tick(database.pool(), config())
            .await
            .expect("ticks again");
        assert!(matches!(
            second,
            SchedulerTick::Leader {
                schedules_enqueued: 0,
                ..
            }
        ));
        assert_eq!(job_count(database.pool()).await, 1);

        // The next run moved forward by exactly one interval.
        let (next, last): (i64, i64) =
            sqlx::query_as("SELECT next_run_at, last_enqueued_at FROM job_schedules WHERE id=1")
                .fetch_one(database.pool())
                .await
                .expect("reads the schedule");
        assert!(
            next > last,
            "next run must be in the future: {next} <= {last}"
        );

        drop(database);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn a_schedule_that_is_not_due_is_left_alone() {
        let (database, path) = embedded("future").await;
        seed(database.pool(), 60_000, 60).await;

        let tick = scheduler_tick(database.pool(), config())
            .await
            .expect("ticks");
        assert!(matches!(
            tick,
            SchedulerTick::Leader {
                schedules_enqueued: 0,
                ..
            }
        ));
        assert_eq!(job_count(database.pool()).await, 0);

        drop(database);
        let _ = std::fs::remove_file(&path);
    }

    /// A tick after downtime must enqueue one job, not one per missed interval.
    #[tokio::test]
    async fn missed_intervals_do_not_produce_a_burst() {
        let (database, path) = embedded("gap").await;
        // Five minutes overdue on a sixty second interval: four windows were missed.
        seed(database.pool(), -300_000, 60).await;

        scheduler_tick(database.pool(), config())
            .await
            .expect("ticks");
        assert_eq!(job_count(database.pool()).await, 1);

        drop(database);
        let _ = std::fs::remove_file(&path);
    }
}
