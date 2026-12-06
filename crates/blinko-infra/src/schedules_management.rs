use crate::{
    jobs::ClaimedJob,
    worker::{JobHandler, JobHandlerRegistry},
};
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::schedules::{Schedule, ScheduleInput, ScheduleRepository},
    domain::note::{NotePatch, NoteRelations},
};
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
const NAME: &str = "native.archiveBlinko";
const KIND: &str = "scheduled.archive";
#[derive(Clone)]
pub struct Repository {
    pool: PgPool,
}
impl Repository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("schedules", e.to_string())
}
type Row = (i64, i64, bool, i32, String, Option<String>);
fn response(r: Row) -> Schedule {
    Schedule {
        id: r.0,
        task: "archiveBlinko".into(),
        interval_seconds: r.1,
        enabled: r.2,
        archive_days: r.3,
        next_run_at: r.4,
        last_enqueued_at: r.5,
    }
}
const COLS: &str = "id,interval_seconds,enabled,(payload->>'archive_days')::integer,next_run_at::text,last_enqueued_at::text";
#[async_trait]
impl ScheduleRepository for Repository {
    async fn list(&self) -> AppResult<Vec<Schedule>> {
        Ok(sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLS} FROM job_schedules WHERE name=$1 AND job_kind=$2"
        ))
        .bind(NAME)
        .bind(KIND)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(response)
        .collect())
    }
    async fn upsert(&self, i: &ScheduleInput) -> AppResult<Schedule> {
        i.validate()?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let r=sqlx::query_as::<_,Row>(&format!("INSERT INTO job_schedules(name,job_kind,payload,interval_seconds,enabled,next_run_at) VALUES($1,$2,$3,$4,$5,now()+$4*interval '1 second') ON CONFLICT(name) DO UPDATE SET payload=excluded.payload,interval_seconds=excluded.interval_seconds,enabled=excluded.enabled,next_run_at=CASE WHEN job_schedules.interval_seconds<>excluded.interval_seconds OR (NOT job_schedules.enabled AND excluded.enabled) THEN excluded.next_run_at ELSE job_schedules.next_run_at END,updated_at=now() WHERE job_schedules.job_kind=excluded.job_kind RETURNING {COLS}")).bind(NAME).bind(KIND).bind(json!({"archive_days":i.archive_days})).bind(i.interval_seconds).bind(i.enabled).fetch_optional(&mut *tx).await.map_err(db)?.ok_or_else(||AppError::InvalidInput("schedule name reserved by another job kind".into()))?;
        tx.commit().await.map_err(db)?;
        Ok(response(r))
    }
    async fn delete(&self, task: &str) -> AppResult<()> {
        if task != "archiveBlinko" {
            return Err(AppError::InvalidInput("unsupported schedule task".into()));
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query("DELETE FROM job_schedules WHERE name=$1 AND job_kind=$2")
            .bind(NAME)
            .bind(KIND)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
}
struct ArchiveHandler {
    pool: PgPool,
}
#[async_trait]
impl JobHandler for ArchiveHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        let days = job.payload.get("archive_days").and_then(|v| v.as_i64());
        if job.kind != KIND
            || job.payload_version != 1
            || job.payload.as_object().is_none_or(|v| v.len() != 1)
            || !days.is_some_and(|v| (1..=36500).contains(&v))
        {
            return Err(AppError::InvalidInput(
                "invalid scheduled archive payload".into(),
            ));
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=$1 AND lock_token=$2 AND lease_generation=$3 AND state='running' AND lease_expires_at>now() FOR UPDATE)").bind(job.id).bind(job.lock_token).bind(job.lease_generation).fetch_one(&mut *tx).await.map_err(db)?;
        if !valid {
            return Err(AppError::unavailable(
                "schedules",
                "worker lease is no longer current",
            ));
        }
        let rows:Vec<(i32,i32)>=sqlx::query_as("SELECT id,\"accountId\" FROM notes WHERE type=0 AND NOT \"isArchived\" AND NOT \"isRecycle\" AND \"createdAt\"<now()-$1*interval '1 day' ORDER BY id FOR UPDATE").bind(days).fetch_all(&mut *tx).await.map_err(db)?;
        for (id, owner) in rows {
            crate::notes::update_in_transaction(
                &mut tx,
                owner,
                id,
                &NotePatch {
                    is_archived: Some(true),
                    ..Default::default()
                },
                &NoteRelations::default(),
            )
            .await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }
}
pub fn register(registry: &mut JobHandlerRegistry, pool: PgPool) -> AppResult<()> {
    registry.register(KIND, Arc::new(ArchiveHandler { pool }))
}
