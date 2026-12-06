use crate::ApiError;
use axum::{
    Json, Router,
    extract::{Extension, State},
    routing::get,
};
use blinko_contract::jobs::{JobStatusResponse, JobSummaryResponse};
use blinko_core::{AppError, RequestContext, application::job_status::JobStatusService};
use std::sync::Arc;
pub fn router<S: Clone + Send + Sync + 'static>(
    repository: Arc<dyn blinko_core::ports::job_status::JobStatusRepository>,
) -> Router<S> {
    Router::new()
        .route("/api/v2/jobs", get(status))
        .with_state(JobStatusService::new(repository))
}
async fn status(
    State(service): State<JobStatusService>,
    Extension(context): Extension<RequestContext>,
) -> Result<Json<JobStatusResponse>, ApiError> {
    let actor = context
        .actor
        .as_ref()
        .ok_or_else(|| AppError::Unauthorized("sign-in required".into()))?;
    let status = service.status(actor).await?;
    Ok(Json(JobStatusResponse {
        counts: status.counts,
        recent: status
            .recent
            .into_iter()
            .map(|job| JobSummaryResponse {
                id: job.id,
                kind: job.kind,
                state: job.state,
                attempts: job.attempts,
            })
            .collect(),
    }))
}
