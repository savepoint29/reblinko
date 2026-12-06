use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use sqlx::PgPool;
use tokio::{
    sync::watch,
    task::JoinHandle,
    time::{MissedTickBehavior, interval, sleep, timeout},
};

use crate::{
    barrier::WriteBarrier,
    jobs::{ClaimedJob, JobDisposition, RetryPolicy},
    queue::JobQueue,
};

#[async_trait]
pub trait JobHandler: Send + Sync {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()>;
}

#[derive(Default)]
pub struct JobHandlerRegistry {
    handlers: BTreeMap<String, Arc<dyn JobHandler>>,
}

impl std::fmt::Debug for JobHandlerRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobHandlerRegistry")
            .field("kinds", &self.handlers.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl JobHandlerRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        kind: impl Into<String>,
        handler: Arc<dyn JobHandler>,
    ) -> AppResult<()> {
        let kind = kind.into();
        if kind.trim().is_empty() {
            return Err(AppError::InvalidInput(
                "job handler kind must not be empty".to_owned(),
            ));
        }
        if self.handlers.insert(kind.clone(), handler).is_some() {
            return Err(AppError::InvalidInput(format!(
                "job handler already registered for {kind}"
            )));
        }
        Ok(())
    }

    #[must_use]
    pub fn supported_kinds(&self) -> Vec<String> {
        self.handlers.keys().cloned().collect()
    }

    #[must_use]
    pub fn get(&self, kind: &str) -> Option<Arc<dyn JobHandler>> {
        self.handlers.get(kind).cloned()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerConfig {
    pub poll_interval: Duration,
    pub lease_duration: Duration,
    pub heartbeat_interval: Duration,
    pub shutdown_grace: Duration,
    pub retry_policy: RetryPolicy,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(1),
            lease_duration: Duration::from_secs(30),
            heartbeat_interval: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(10),
            retry_policy: RetryPolicy::default(),
        }
    }
}

impl WorkerConfig {
    pub fn validate(&self) -> AppResult<()> {
        if self.poll_interval.is_zero()
            || self.lease_duration.is_zero()
            || self.heartbeat_interval.is_zero()
            || self.shutdown_grace.is_zero()
        {
            return Err(AppError::InvalidInput(
                "worker durations must be greater than zero".to_owned(),
            ));
        }
        if self.heartbeat_interval >= self.lease_duration {
            return Err(AppError::InvalidInput(
                "worker heartbeat interval must be shorter than lease duration".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerTick {
    Idle,
    Succeeded(i64),
    Retried(i64),
    Dead(i64),
    Fenced(i64),
}

pub async fn worker_tick(
    pool: &PgPool,
    registry: &JobHandlerRegistry,
    config: WorkerConfig,
) -> AppResult<WorkerTick> {
    let queue = crate::queue::PostgresJobQueue::new(pool.clone());
    let barrier = crate::barrier::PostgresWriteBarrier::new(pool.clone());
    worker_tick_with(&queue, &barrier, registry, config).await
}

/// Backend-neutral tick. The PostgreSQL entry point above delegates here so both
/// backends share one execution policy (lease, heartbeat, fencing, settlement).
pub async fn worker_tick_with(
    queue: &dyn JobQueue,
    barrier: &dyn WriteBarrier,
    registry: &JobHandlerRegistry,
    config: WorkerConfig,
) -> AppResult<WorkerTick> {
    config.validate()?;
    let kinds = registry.supported_kinds();
    if kinds.is_empty() {
        return Ok(WorkerTick::Idle);
    }

    let guard = match barrier.enter_shared().await {
        Ok(Some(guard)) => guard,
        // Paused or unavailable: skip this tick rather than failing the loop.
        _ => return Ok(WorkerTick::Idle),
    };
    let mut guard = Some(guard);

    queue.recover_expired_final_attempts(&kinds).await?;
    let job = queue.claim_next(&kinds, config.lease_duration).await?;

    let Some(job) = job else {
        return Ok(WorkerTick::Idle);
    };
    let Some(handler) = registry.get(&job.kind) else {
        return Ok(WorkerTick::Fenced(job.id));
    };

    if job.kind == "backup.create" {
        // Backup takes the exclusive barrier itself; holding shared would deadlock.
        drop(guard.take());
    }
    execute_claimed_job(queue, handler, job, config).await
}

async fn execute_claimed_job(
    queue: &dyn JobQueue,
    handler: Arc<dyn JobHandler>,
    job: ClaimedJob,
    config: WorkerConfig,
) -> AppResult<WorkerTick> {
    let mut heartbeat_timer = interval(config.heartbeat_interval);
    heartbeat_timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    heartbeat_timer.tick().await;

    let handler_future = handler.handle(&job);
    tokio::pin!(handler_future);

    let handler_result = loop {
        tokio::select! {
            result = &mut handler_future => break result,
            _ = heartbeat_timer.tick() => {
                if !queue.heartbeat(job.lease(), config.lease_duration).await? {
                    return Ok(WorkerTick::Fenced(job.id));
                }
            }
        }
    };

    match handler_result {
        Ok(()) => {
            if queue.mark_succeeded(job.lease()).await? {
                Ok(WorkerTick::Succeeded(job.id))
            } else {
                Ok(WorkerTick::Fenced(job.id))
            }
        }
        Err(error) => {
            let message = error.to_string();
            match queue
                .retry_or_dead_letter(&job, &message, config.retry_policy)
                .await?
            {
                Some(JobDisposition::Pending) => Ok(WorkerTick::Retried(job.id)),
                Some(JobDisposition::Dead) => Ok(WorkerTick::Dead(job.id)),
                None => Ok(WorkerTick::Fenced(job.id)),
            }
        }
    }
}

pub async fn run_worker(
    pool: PgPool,
    registry: Arc<JobHandlerRegistry>,
    config: WorkerConfig,
    shutdown: watch::Receiver<bool>,
) -> AppResult<()> {
    let queue = Arc::new(crate::queue::PostgresJobQueue::new(pool.clone()));
    let barrier = Arc::new(crate::barrier::PostgresWriteBarrier::new(pool));
    run_worker_with(queue, barrier, registry, config, shutdown).await
}

/// How much work a one-shot drain may do.
///
/// `max_jobs` bounds the wrong kind of job (a run that keeps retrying); `max_duration`
/// bounds a single slow handler. Both are needed: a platform invocation has a wall
/// clock limit, but a stuck queue must not consume it and then die mid-lease.
#[derive(Clone, Copy, Debug)]
pub struct DrainBudget {
    pub max_jobs: usize,
    pub max_duration: Duration,
}

impl Default for DrainBudget {
    fn default() -> Self {
        Self {
            max_jobs: 100,
            max_duration: Duration::from_secs(50),
        }
    }
}

/// Outcome of [`drain_once`], kept additive so a caller can tell "nothing to do"
/// from "stopped because it ran out of time" - both look like "short run".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainReport {
    pub succeeded: usize,
    pub retried: usize,
    pub dead: usize,
    pub fenced: usize,
    /// The queue was empty when the drain stopped.
    pub idle: bool,
    /// The drain stopped on its own budget, not because the queue was empty.
    pub budget_exhausted: bool,
}

impl DrainReport {
    #[must_use]
    pub fn processed(&self) -> usize {
        self.succeeded + self.retried + self.dead + self.fenced
    }
}

/// Runs ticks until the queue is empty or the budget is spent.
///
/// This is the executor for platforms that cannot keep a background loop alive
/// (Vercel's 300 s invocation ceiling, a Cron job, an operator running one command).
/// It deliberately reuses `worker_tick_with`: lease, fencing, backoff and settlement
/// must not fork between the long-running and one-shot paths, or the two would drift
/// in exactly the situations that are hardest to observe.
pub async fn drain_once(
    queue: &dyn JobQueue,
    barrier: &dyn WriteBarrier,
    registry: &JobHandlerRegistry,
    config: WorkerConfig,
    budget: DrainBudget,
) -> AppResult<DrainReport> {
    config.validate()?;
    if budget.max_jobs == 0 || budget.max_duration.is_zero() {
        return Err(AppError::InvalidInput(
            "drain budget must be greater than zero".to_owned(),
        ));
    }

    let started = Instant::now();
    let mut report = DrainReport::default();
    loop {
        if report.processed() >= budget.max_jobs {
            report.budget_exhausted = true;
            return Ok(report);
        }
        if started.elapsed() >= budget.max_duration {
            report.budget_exhausted = true;
            return Ok(report);
        }

        match worker_tick_with(queue, barrier, registry, config).await? {
            WorkerTick::Idle => {
                report.idle = true;
                return Ok(report);
            }
            WorkerTick::Succeeded(_) => report.succeeded += 1,
            WorkerTick::Retried(_) => report.retried += 1,
            WorkerTick::Dead(_) => report.dead += 1,
            WorkerTick::Fenced(_) => report.fenced += 1,
        }
    }
}

pub async fn run_worker_with(
    queue: Arc<dyn JobQueue>,
    barrier: Arc<dyn WriteBarrier>,
    registry: Arc<JobHandlerRegistry>,
    config: WorkerConfig,
    mut shutdown: watch::Receiver<bool>,
) -> AppResult<()> {
    config.validate()?;

    loop {
        if *shutdown.borrow() {
            return Ok(());
        }

        let task_queue = queue.clone();
        let task_barrier = barrier.clone();
        let task_registry = registry.clone();
        let mut task: JoinHandle<AppResult<WorkerTick>> = tokio::spawn(async move {
            worker_tick_with(
                task_queue.as_ref(),
                task_barrier.as_ref(),
                &task_registry,
                config,
            )
            .await
        });

        tokio::select! {
            result = &mut task => {
                match result {
                    Ok(Ok(WorkerTick::Idle)) => {}
                    Ok(Ok(tick)) => tracing::debug!(?tick, "worker tick completed"),
                    Ok(Err(error)) => tracing::error!(%error, "worker tick failed"),
                    Err(error) => tracing::error!(%error, "worker tick task failed"),
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    match timeout(config.shutdown_grace, &mut task).await {
                        Ok(Ok(Ok(tick))) => tracing::debug!(?tick, "worker drained active job"),
                        Ok(Ok(Err(error))) => tracing::error!(%error, "worker drain failed"),
                        Ok(Err(error)) => tracing::error!(%error, "worker drain task failed"),
                        Err(_) => {
                            tracing::warn!("worker shutdown grace expired; abandoning active lease");
                            task.abort();
                            let _ = task.await;
                        }
                    }
                    return Ok(());
                }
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
