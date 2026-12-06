//! Admin-only non-AI interval schedules.
use crate::{ActorContext, AppError, AppResult};
use async_trait::async_trait;
use std::sync::Arc;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub id: i64,
    pub task: String,
    pub interval_seconds: i64,
    pub enabled: bool,
    pub archive_days: i32,
    pub next_run_at: String,
    pub last_enqueued_at: Option<String>,
}
#[derive(Clone, Debug)]
pub struct ScheduleInput {
    pub task: String,
    pub interval_seconds: i64,
    pub enabled: bool,
    pub archive_days: i32,
}
impl ScheduleInput {
    pub fn validate(&self) -> AppResult<()> {
        if self.task != "archiveBlinko"
            || !(60..=31536000).contains(&self.interval_seconds)
            || !(1..=36500).contains(&self.archive_days)
        {
            return Err(AppError::InvalidInput("supported task is archiveBlinko, interval 60..31536000 seconds, archive_days 1..36500".into()));
        }
        Ok(())
    }
}
#[async_trait]
pub trait ScheduleRepository: Send + Sync {
    async fn list(&self) -> AppResult<Vec<Schedule>>;
    async fn upsert(&self, input: &ScheduleInput) -> AppResult<Schedule>;
    async fn delete(&self, task: &str) -> AppResult<()>;
}
#[derive(Clone)]
pub struct SchedulesService {
    repository: Arc<dyn ScheduleRepository>,
}
impl SchedulesService {
    pub fn new(repository: Arc<dyn ScheduleRepository>) -> Self {
        Self { repository }
    }
    pub async fn list(&self, actor: &ActorContext) -> AppResult<Vec<Schedule>> {
        admin(actor)?;
        self.repository.list().await
    }
    pub async fn upsert(&self, actor: &ActorContext, input: &ScheduleInput) -> AppResult<Schedule> {
        admin(actor)?;
        input.validate()?;
        self.repository.upsert(input).await
    }
    pub async fn delete(&self, actor: &ActorContext, task: &str) -> AppResult<()> {
        admin(actor)?;
        if task != "archiveBlinko" {
            return Err(AppError::InvalidInput("unsupported schedule task".into()));
        }
        self.repository.delete(task).await
    }
}
fn admin(actor: &ActorContext) -> AppResult<()> {
    if actor.role == "superadmin" {
        Ok(())
    } else {
        Err(AppError::Forbidden("superadmin required".into()))
    }
}
