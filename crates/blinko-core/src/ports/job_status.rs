use crate::{AppResult, application::job_status::JobStatus};
use async_trait::async_trait;
#[async_trait]
pub trait JobStatusRepository: Send + Sync {
    async fn status(&self) -> AppResult<JobStatus>;
}
