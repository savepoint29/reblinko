use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use blinko_contract::jobs::JobSpec;
use blinko_core::{AppError, AppResult};
use blinko_infra::{
    config::AppConfig,
    jobs::{EnqueueOptions, RetryPolicy, enqueue_job_with_options},
    postgres::Database,
    worker::{JobHandler, JobHandlerRegistry, WorkerConfig, WorkerTick, run_worker, worker_tick},
};
use serde_json::json;
use tokio::sync::{Notify, watch};
use uuid::Uuid;

struct SuccessHandler;

#[async_trait]
impl JobHandler for SuccessHandler {
    async fn handle(&self, _job: &blinko_infra::jobs::ClaimedJob) -> AppResult<()> {
        Ok(())
    }
}

struct FailHandler;

#[async_trait]
impl JobHandler for FailHandler {
    async fn handle(&self, _job: &blinko_infra::jobs::ClaimedJob) -> AppResult<()> {
        Err(AppError::Internal("planned worker failure".to_owned()))
    }
}

struct SleepHandler {
    started: Option<Arc<Notify>>,
    duration: Duration,
}

#[async_trait]
impl JobHandler for SleepHandler {
    async fn handle(&self, _job: &blinko_infra::jobs::ClaimedJob) -> AppResult<()> {
        if let Some(started) = &self.started {
            started.notify_one();
        }
        tokio::time::sleep(self.duration).await;
        Ok(())
    }
}

struct ControlledHandler {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl JobHandler for ControlledHandler {
    async fn handle(&self, _job: &blinko_infra::jobs::ClaimedJob) -> AppResult<()> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn p5_worker_runtime_contract() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    let namespace = format!("p5.2.{}", Uuid::new_v4());
    cleanup(database.pool(), &namespace).await;

    let config = quick_config();

    // Production P5.2 behavior: unsupported jobs are neither claimed nor
    // recovered by a worker whose registry does not contain their kind.
    let supported_kind = format!("{namespace}.supported");
    let unsupported_kind = format!("{namespace}.unsupported");
    let mut registry = JobHandlerRegistry::new();
    registry
        .register(&supported_kind, Arc::new(SuccessHandler))
        .expect("register supported handler");

    let unsupported_id = enqueue(
        database.pool(),
        &unsupported_kind,
        1,
        format!("{namespace}:unsupported"),
    )
    .await;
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
    .bind(unsupported_id)
    .bind(Uuid::new_v4())
    .execute(database.pool())
    .await
    .expect("expire unsupported job");

    assert_eq!(
        worker_tick(database.pool(), &registry, config)
            .await
            .expect("idle unsupported tick"),
        WorkerTick::Idle
    );
    let unsupported_state: String = sqlx::query_scalar("SELECT state FROM jobs WHERE id = $1")
        .bind(unsupported_id)
        .fetch_one(database.pool())
        .await
        .expect("unsupported state");
    assert_eq!(unsupported_state, "running");

    // Registered work dispatches and succeeds.
    let success_id = enqueue(
        database.pool(),
        &supported_kind,
        3,
        format!("{namespace}:success"),
    )
    .await;
    assert_eq!(
        worker_tick(database.pool(), &registry, config)
            .await
            .expect("success tick"),
        WorkerTick::Succeeded(success_id)
    );

    // Long-running handlers keep their lease alive with heartbeats.
    let heartbeat_kind = format!("{namespace}.heartbeat");
    let mut heartbeat_registry = JobHandlerRegistry::new();
    heartbeat_registry
        .register(
            &heartbeat_kind,
            Arc::new(SleepHandler {
                started: None,
                duration: Duration::from_millis(180),
            }),
        )
        .expect("register heartbeat handler");
    let heartbeat_id = enqueue(
        database.pool(),
        &heartbeat_kind,
        3,
        format!("{namespace}:heartbeat"),
    )
    .await;
    assert_eq!(
        worker_tick(database.pool(), &heartbeat_registry, config)
            .await
            .expect("heartbeat tick"),
        WorkerTick::Succeeded(heartbeat_id)
    );

    // Handler errors retry until max_attempts and then dead-letter.
    let fail_kind = format!("{namespace}.fail");
    let mut fail_registry = JobHandlerRegistry::new();
    fail_registry
        .register(&fail_kind, Arc::new(FailHandler))
        .expect("register fail handler");
    let fail_id = enqueue(database.pool(), &fail_kind, 2, format!("{namespace}:fail")).await;
    assert_eq!(
        worker_tick(database.pool(), &fail_registry, config)
            .await
            .expect("retry tick"),
        WorkerTick::Retried(fail_id)
    );
    sqlx::query("UPDATE jobs SET available_at = now() - interval '1 second' WHERE id = $1")
        .bind(fail_id)
        .execute(database.pool())
        .await
        .expect("make retry available");
    assert_eq!(
        worker_tick(database.pool(), &fail_registry, config)
            .await
            .expect("dead tick"),
        WorkerTick::Dead(fail_id)
    );

    // A crashed worker's expired lease is reclaimed by the next worker.
    let reclaim_kind = format!("{namespace}.reclaim");
    let mut reclaim_registry = JobHandlerRegistry::new();
    reclaim_registry
        .register(&reclaim_kind, Arc::new(SuccessHandler))
        .expect("register reclaim handler");
    let reclaim_id = enqueue(
        database.pool(),
        &reclaim_kind,
        3,
        format!("{namespace}:reclaim"),
    )
    .await;
    sqlx::query(
        r#"
        UPDATE jobs
        SET state = 'running',
            attempts = 1,
            lock_token = $2,
            lease_generation = 1,
            lease_expires_at = now() - interval '1 second'
        WHERE id = $1
        "#,
    )
    .bind(reclaim_id)
    .bind(Uuid::new_v4())
    .execute(database.pool())
    .await
    .expect("seed expired lease");
    assert_eq!(
        worker_tick(database.pool(), &reclaim_registry, config)
            .await
            .expect("reclaim tick"),
        WorkerTick::Succeeded(reclaim_id)
    );
    let reclaim_attempts: i32 = sqlx::query_scalar("SELECT attempts FROM jobs WHERE id = $1")
        .bind(reclaim_id)
        .fetch_one(database.pool())
        .await
        .expect("reclaim attempts");
    assert_eq!(reclaim_attempts, 2);

    // If ownership changes while a handler is active, heartbeat fencing stops
    // the stale handler from committing success.
    let fence_kind = format!("{namespace}.fence");
    let started = Arc::new(Notify::new());
    let mut fence_registry = JobHandlerRegistry::new();
    fence_registry
        .register(
            &fence_kind,
            Arc::new(SleepHandler {
                started: Some(started.clone()),
                duration: Duration::from_millis(250),
            }),
        )
        .expect("register fence handler");
    let fence_id = enqueue(
        database.pool(),
        &fence_kind,
        3,
        format!("{namespace}:fence"),
    )
    .await;
    let pool = database.pool().clone();
    let fence_task =
        tokio::spawn(async move { worker_tick(&pool, &fence_registry, quick_config()).await });
    started.notified().await;
    sqlx::query(
        r#"
        UPDATE jobs
        SET lock_token = $2,
            lease_generation = lease_generation + 1,
            lease_expires_at = now() + interval '1 second'
        WHERE id = $1
        "#,
    )
    .bind(fence_id)
    .bind(Uuid::new_v4())
    .execute(database.pool())
    .await
    .expect("fence active worker");
    assert_eq!(
        fence_task
            .await
            .expect("fence task join")
            .expect("fence tick"),
        WorkerTick::Fenced(fence_id)
    );
    let fence_state: String = sqlx::query_scalar("SELECT state FROM jobs WHERE id = $1")
        .bind(fence_id)
        .fetch_one(database.pool())
        .await
        .expect("fence state");
    assert_eq!(fence_state, "running");

    // Shutdown stops new claims but allows the active job to drain within the
    // configured grace period.
    let drain_kind = format!("{namespace}.drain");
    let drain_started = Arc::new(Notify::new());
    let drain_release = Arc::new(Notify::new());
    let mut drain_registry = JobHandlerRegistry::new();
    drain_registry
        .register(
            &drain_kind,
            Arc::new(ControlledHandler {
                started: drain_started.clone(),
                release: drain_release.clone(),
            }),
        )
        .expect("register drain handler");
    let drain_id = enqueue(
        database.pool(),
        &drain_kind,
        3,
        format!("{namespace}:drain"),
    )
    .await;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let pool = database.pool().clone();
    let worker_task = tokio::spawn(async move {
        run_worker(
            pool,
            Arc::new(drain_registry),
            WorkerConfig {
                shutdown_grace: Duration::from_millis(500),
                ..quick_config()
            },
            shutdown_rx,
        )
        .await
    });
    drain_started.notified().await;
    shutdown_tx.send(true).expect("send shutdown");
    tokio::time::sleep(Duration::from_millis(25)).await;
    drain_release.notify_one();
    worker_task
        .await
        .expect("worker join")
        .expect("worker graceful shutdown");
    let drain_state: String = sqlx::query_scalar("SELECT state FROM jobs WHERE id = $1")
        .bind(drain_id)
        .fetch_one(database.pool())
        .await
        .expect("drain state");
    assert_eq!(drain_state, "succeeded");

    cleanup(database.pool(), &namespace).await;
}

fn quick_config() -> WorkerConfig {
    WorkerConfig {
        poll_interval: Duration::from_millis(10),
        lease_duration: Duration::from_millis(100),
        heartbeat_interval: Duration::from_millis(20),
        shutdown_grace: Duration::from_millis(300),
        retry_policy: RetryPolicy {
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
    }
}

async fn enqueue(pool: &sqlx::PgPool, kind: &str, max_attempts: i32, key: String) -> i64 {
    let mut connection = pool.acquire().await.expect("enqueue connection");
    enqueue_job_with_options(
        &mut connection,
        &JobSpec::new(kind, json!({"kind": kind})),
        &EnqueueOptions {
            max_attempts,
            idempotency_key: Some(key),
            ..EnqueueOptions::default()
        },
    )
    .await
    .expect("enqueue worker job")
}

async fn cleanup(pool: &sqlx::PgPool, namespace: &str) {
    sqlx::query("DELETE FROM jobs WHERE kind LIKE $1")
        .bind(format!("{namespace}.%"))
        .execute(pool)
        .await
        .expect("cleanup P5.2 jobs");
}
