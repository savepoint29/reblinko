//! The embedded engine must actually drain jobs, not merely compile.
//!
//! This is a wiring test: it proves the SQLite queue, the shared barrier and the worker
//! agree on claiming and settling a lease. The domain handlers are covered elsewhere;
//! what has never been exercised before is the embedded path from an inserted row to a
//! settled job.
use async_trait::async_trait;
use blinko_core::AppResult;
use blinko_infra::{
    jobs::ClaimedJob,
    sqlite::{database::SqliteDatabase, queue::SqliteJobQueue},
    worker::{DrainBudget, DrainReport, JobHandler, JobHandlerRegistry, WorkerConfig, drain_once},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const KIND: &str = "embedded.probe.v1";

struct Probe(Arc<AtomicUsize>);

#[async_trait]
impl JobHandler for Probe {
    async fn handle(&self, _job: &ClaimedJob) -> AppResult<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

async fn embedded() -> (SqliteDatabase, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("blinko-worker-{}.db", uuid::Uuid::new_v4()));
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    (database, path)
}

#[tokio::test]
async fn a_job_inserted_into_sqlite_is_claimed_and_settled() {
    let (database, path) = embedded().await;
    // The queue and the worker must share one barrier instance, or the worker would
    // keep writing while a restore holds the gate.
    let queue = Arc::new(SqliteJobQueue::new(database.pool().clone()));
    let barrier = database.barrier();

    let ran = Arc::new(AtomicUsize::new(0));
    let mut registry = JobHandlerRegistry::new();
    registry
        .register(KIND, Arc::new(Probe(ran.clone())))
        .expect("registers the probe");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    sqlx::query::<sqlx::Sqlite>("INSERT INTO jobs(kind,payload,available_at) VALUES(?1,'{}',?2)")
        .bind(KIND)
        .bind(now)
        .execute(database.pool())
        .await
        .expect("inserts a due job");

    let report: DrainReport = drain_once(
        queue.as_ref(),
        barrier.as_ref(),
        &registry,
        WorkerConfig::default(),
        DrainBudget::default(),
    )
    .await
    .expect("drains");

    assert_eq!(report.succeeded, 1, "report: {report:?}");
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "the handler must have run exactly once"
    );

    // Settled means settled: a second drain finds nothing to claim.
    let again = drain_once(
        queue.as_ref(),
        barrier.as_ref(),
        &registry,
        WorkerConfig::default(),
        DrainBudget::default(),
    )
    .await
    .expect("drains again");
    assert_eq!(again.succeeded, 0, "report: {again:?}");
    assert_eq!(ran.load(Ordering::SeqCst), 1);

    drop(database);
    let _ = std::fs::remove_file(&path);
}

/// A failing handler must not settle as succeeded; it has to be retried.
#[tokio::test]
async fn a_failing_job_is_retried_not_settled() {
    struct Failing;
    #[async_trait]
    impl JobHandler for Failing {
        async fn handle(&self, _job: &ClaimedJob) -> AppResult<()> {
            Err(blinko_core::AppError::unavailable(
                "probe",
                "deliberate failure",
            ))
        }
    }

    let (database, path) = embedded().await;
    let queue = Arc::new(SqliteJobQueue::new(database.pool().clone()));
    let barrier = database.barrier();
    let mut registry = JobHandlerRegistry::new();
    registry
        .register(KIND, Arc::new(Failing))
        .expect("registers");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    sqlx::query::<sqlx::Sqlite>("INSERT INTO jobs(kind,payload,available_at) VALUES(?1,'{}',?2)")
        .bind(KIND)
        .bind(now)
        .execute(database.pool())
        .await
        .expect("inserts a due job");

    let report = drain_once(
        queue.as_ref(),
        barrier.as_ref(),
        &registry,
        WorkerConfig::default(),
        DrainBudget::default(),
    )
    .await
    .expect("drains");

    assert_eq!(report.succeeded, 0, "report: {report:?}");
    assert_eq!(
        report.retried, 1,
        "a failure must be retried, not swallowed: {report:?}"
    );

    let state: String = sqlx::query_scalar("SELECT state FROM jobs WHERE kind=?1")
        .bind(KIND)
        .fetch_one(database.pool())
        .await
        .expect("reads state");
    assert_ne!(state, "succeeded");

    drop(database);
    let _ = std::fs::remove_file(&path);
}
