use std::time::Duration;

use blinko_contract::jobs::JobSpec;
use blinko_infra::{
    config::AppConfig,
    jobs::{EnqueueOptions, enqueue_job_with_options},
    postgres::Database,
    scheduler::{SCHEDULER_ADVISORY_LOCK_KEY, SchedulerConfig, SchedulerTick, scheduler_tick},
};
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn p5_scheduler_contract() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    let namespace = format!("p5.4.{}", Uuid::new_v4());
    cleanup(database.pool(), &namespace).await;

    let config = SchedulerConfig {
        poll_interval: Duration::from_millis(10),
        batch_size: 100,
    };

    // 1-3. Due schedule enqueues exactly one job with frozen queue metadata,
    // and an immediate next tick does not duplicate it.
    let due_id = insert_schedule(
        database.pool(),
        ScheduleSeed {
            name: format!("{namespace}.due"),
            job_kind: format!("{namespace}.job"),
            payload: json!({"source": "due"}),
            payload_version: 3,
            max_attempts: 7,
            interval_seconds: 60,
            enabled: true,
            next_run_expression: "now() - interval '5 seconds'",
        },
    )
    .await;

    assert_eq!(
        scheduler_tick(database.pool(), config)
            .await
            .expect("first scheduler tick"),
        SchedulerTick::Leader {
            schedules_enqueued: 1,
            expired_jobs_dead: 0,
        }
    );

    let due_job: (String, serde_json::Value, i32, i32, Option<String>) = sqlx::query_as(
        r#"
        SELECT kind, payload, payload_version, max_attempts, idempotency_key
        FROM jobs
        WHERE idempotency_key LIKE $1
        "#,
    )
    .bind(format!("schedule:{due_id}:%"))
    .fetch_one(database.pool())
    .await
    .expect("scheduled job");
    assert_eq!(due_job.0, format!("{namespace}.job"));
    assert_eq!(due_job.1, json!({"source": "due"}));
    assert_eq!(due_job.2, 3);
    assert_eq!(due_job.3, 7);
    assert!(
        due_job
            .4
            .as_deref()
            .is_some_and(|key| key.starts_with(&format!("schedule:{due_id}:")))
    );

    assert_eq!(
        scheduler_tick(database.pool(), config)
            .await
            .expect("immediate second tick"),
        SchedulerTick::Leader {
            schedules_enqueued: 0,
            expired_jobs_dead: 0,
        }
    );
    let due_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE idempotency_key LIKE $1")
            .bind(format!("schedule:{due_id}:%"))
            .fetch_one(database.pool())
            .await
            .expect("due job count");
    assert_eq!(due_count, 1);

    // 4-5. Many missed intervals coalesce into one enqueue and next_run_at
    // jumps directly into the future.
    let missed_id = insert_schedule(
        database.pool(),
        ScheduleSeed {
            name: format!("{namespace}.missed"),
            job_kind: format!("{namespace}.missed-job"),
            payload: json!({"source": "missed"}),
            payload_version: 1,
            max_attempts: 5,
            interval_seconds: 60,
            enabled: true,
            next_run_expression: "now() - interval '1 hour'",
        },
    )
    .await;

    assert_eq!(
        scheduler_tick(database.pool(), config)
            .await
            .expect("missed interval tick"),
        SchedulerTick::Leader {
            schedules_enqueued: 1,
            expired_jobs_dead: 0,
        }
    );
    let missed_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE idempotency_key LIKE $1")
            .bind(format!("schedule:{missed_id}:%"))
            .fetch_one(database.pool())
            .await
            .expect("missed count");
    assert_eq!(missed_count, 1);
    let (next_after_enqueue, within_one_interval): (bool, bool) = sqlx::query_as(
        r#"
        SELECT
            next_run_at > last_enqueued_at,
            next_run_at <= last_enqueued_at + interval '60 seconds'
        FROM job_schedules
        WHERE id = $1
        "#,
    )
    .bind(missed_id)
    .fetch_one(database.pool())
    .await
    .expect("advanced next run");
    assert!(next_after_enqueue);
    assert!(within_one_interval);

    // Isolate the remaining contract cases from the just-validated recurring
    // schedule. On a wall-clock boundary it can become due again while this
    // integration test continues, which is valid scheduler behavior but would
    // make later assertions observe an unrelated enqueue.
    sqlx::query("UPDATE job_schedules SET enabled = FALSE WHERE id = $1")
        .bind(missed_id)
        .execute(database.pool())
        .await
        .expect("disable validated missed schedule");

    // 6. Disabled schedules are ignored even when overdue.
    let disabled_id = insert_schedule(
        database.pool(),
        ScheduleSeed {
            name: format!("{namespace}.disabled"),
            job_kind: format!("{namespace}.disabled-job"),
            payload: json!({"source": "disabled"}),
            payload_version: 1,
            max_attempts: 5,
            interval_seconds: 60,
            enabled: false,
            next_run_expression: "now() - interval '1 hour'",
        },
    )
    .await;
    assert_eq!(
        scheduler_tick(database.pool(), config)
            .await
            .expect("disabled tick"),
        SchedulerTick::Leader {
            schedules_enqueued: 0,
            expired_jobs_dead: 0,
        }
    );
    let disabled_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE idempotency_key LIKE $1")
            .bind(format!("schedule:{disabled_id}:%"))
            .fetch_one(database.pool())
            .await
            .expect("disabled job count");
    assert_eq!(disabled_count, 0);

    // 7. Scheduler performs lightweight expired-final-attempt maintenance.
    let expired_kind = format!("{namespace}.expired-final");
    let mut connection = database.pool().acquire().await.expect("expired connection");
    let expired_job_id = enqueue_job_with_options(
        &mut connection,
        &JobSpec::new(&expired_kind, json!({"expired": true})),
        &EnqueueOptions {
            max_attempts: 1,
            idempotency_key: Some(format!("{namespace}:expired-final")),
            ..EnqueueOptions::default()
        },
    )
    .await
    .expect("enqueue expired-final job");
    drop(connection);

    sqlx::query(
        r#"
        UPDATE jobs
        SET state = 'running',
            attempts = max_attempts,
            lock_token = $2,
            lease_generation = 1,
            lease_expires_at = now() - interval '1 second'
        WHERE id = $1
        "#,
    )
    .bind(expired_job_id)
    .bind(Uuid::new_v4())
    .execute(database.pool())
    .await
    .expect("expire final attempt");

    assert_eq!(
        scheduler_tick(database.pool(), config)
            .await
            .expect("expired maintenance tick"),
        SchedulerTick::Leader {
            schedules_enqueued: 0,
            expired_jobs_dead: 1,
        }
    );
    let expired_row: (String, Option<String>) =
        sqlx::query_as("SELECT state, last_error FROM jobs WHERE id = $1")
            .bind(expired_job_id)
            .fetch_one(database.pool())
            .await
            .expect("expired row");
    assert_eq!(expired_row.0, "dead");
    assert_eq!(
        expired_row.1.as_deref(),
        Some("lease expired after final attempt")
    );

    // 8-9. A second scheduler stays standby while the transaction-scoped
    // advisory lock is held, then leadership resumes immediately after release.
    let mut leader_tx = database.pool().begin().await.expect("leader transaction");
    let lock_acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(SCHEDULER_ADVISORY_LOCK_KEY)
        .fetch_one(&mut *leader_tx)
        .await
        .expect("hold scheduler lock");
    assert!(lock_acquired);

    assert_eq!(
        scheduler_tick(database.pool(), config)
            .await
            .expect("standby tick"),
        SchedulerTick::Standby
    );

    leader_tx.commit().await.expect("release scheduler lock");
    assert_eq!(
        scheduler_tick(database.pool(), config)
            .await
            .expect("leadership resumed"),
        SchedulerTick::Leader {
            schedules_enqueued: 0,
            expired_jobs_dead: 0,
        }
    );

    cleanup(database.pool(), &namespace).await;
}

struct ScheduleSeed {
    name: String,
    job_kind: String,
    payload: serde_json::Value,
    payload_version: i32,
    max_attempts: i32,
    interval_seconds: i64,
    enabled: bool,
    next_run_expression: &'static str,
}

async fn insert_schedule(pool: &sqlx::PgPool, seed: ScheduleSeed) -> i64 {
    let sql = format!(
        r#"
        INSERT INTO job_schedules (
            name,
            job_kind,
            payload,
            payload_version,
            max_attempts,
            interval_seconds,
            enabled,
            next_run_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, {next_run_expression})
        RETURNING id
        "#,
        next_run_expression = seed.next_run_expression
    );

    sqlx::query_scalar(&sql)
        .bind(seed.name)
        .bind(seed.job_kind)
        .bind(seed.payload)
        .bind(seed.payload_version)
        .bind(seed.max_attempts)
        .bind(seed.interval_seconds)
        .bind(seed.enabled)
        .fetch_one(pool)
        .await
        .expect("insert schedule")
}

async fn cleanup(pool: &sqlx::PgPool, namespace: &str) {
    sqlx::query("DELETE FROM jobs WHERE kind LIKE $1 OR idempotency_key LIKE $2")
        .bind(format!("{namespace}.%"))
        .bind(format!("{namespace}:%"))
        .execute(pool)
        .await
        .expect("cleanup scheduler jobs");

    sqlx::query("DELETE FROM job_schedules WHERE name LIKE $1")
        .bind(format!("{namespace}.%"))
        .execute(pool)
        .await
        .expect("cleanup schedules");
}
