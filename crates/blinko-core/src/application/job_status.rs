use crate::{ActorContext, AppError, AppResult, ports::job_status::JobStatusRepository};
use std::{collections::BTreeMap, sync::Arc};
#[derive(Clone, Debug)]
pub struct JobSummary {
    pub id: i64,
    pub kind: String,
    pub state: String,
    pub attempts: i32,
}
#[derive(Clone, Debug)]
pub struct JobStatus {
    pub counts: BTreeMap<String, i64>,
    pub recent: Vec<JobSummary>,
}
#[derive(Clone)]
pub struct JobStatusService {
    repository: Arc<dyn JobStatusRepository>,
}
impl JobStatusService {
    pub fn new(repository: Arc<dyn JobStatusRepository>) -> Self {
        Self { repository }
    }
    pub async fn status(&self, actor: &ActorContext) -> AppResult<JobStatus> {
        if actor.role != "superadmin" {
            return Err(AppError::Forbidden(
                "instance administrator required".into(),
            ));
        }
        self.repository.status().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Repository;
    #[async_trait::async_trait]
    impl JobStatusRepository for Repository {
        async fn status(&self) -> AppResult<JobStatus> {
            panic!("unauthorized access reached repository")
        }
    }
    #[test]
    fn ordinary_user_cannot_observe_instance_jobs() {
        use futures_util::FutureExt;
        let service = JobStatusService::new(Arc::new(Repository));
        assert!(matches!(
            service
                .status(&ActorContext {
                    account_id: 1,
                    role: "user".into()
                })
                .now_or_never()
                .expect("permission checks complete before repository IO"),
            Err(AppError::Forbidden(_))
        ));
    }
}
