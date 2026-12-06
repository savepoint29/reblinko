use crate::ApiError;
use crate::database_handle::DatabaseHandle;
use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    routing::get,
};
use blinko_core::{
    ActorContext, AppError, RequestContext,
    application::schedules::{Schedule, ScheduleInput, SchedulesService},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
#[derive(Serialize)]
pub struct ScheduleResponse {
    pub id: i64,
    pub task: String,
    pub interval_seconds: i64,
    pub enabled: bool,
    pub archive_days: i32,
    pub next_run_at: String,
    pub last_enqueued_at: Option<String>,
}
impl From<Schedule> for ScheduleResponse {
    fn from(s: Schedule) -> Self {
        Self {
            id: s.id,
            task: s.task,
            interval_seconds: s.interval_seconds,
            enabled: s.enabled,
            archive_days: s.archive_days,
            next_run_at: s.next_run_at,
            last_enqueued_at: s.last_enqueued_at,
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertRequest {
    pub task: String,
    pub interval_seconds: i64,
    pub enabled: bool,
    pub archive_days: i32,
}
/// The schedule store for whichever engine this deployment runs.
///
/// The scheduler tick itself is already engine-specific (`sqlite::scheduler`); what
/// this route needs is only the repository, so one service type serves both.
pub fn router<S: Clone + Send + Sync + 'static>(database: DatabaseHandle) -> Router<S> {
    let repository: Arc<dyn blinko_core::application::schedules::ScheduleRepository> =
        match database {
            DatabaseHandle::Postgres(pool) => {
                Arc::new(blinko_infra::schedules_management::Repository::new(pool))
            }
            DatabaseHandle::Sqlite(pool) => Arc::new(
                blinko_infra::sqlite::schedules_management::Repository::new(pool),
            ),
        };
    Router::new()
        .route("/api/v2/schedules", get(list).put(upsert))
        .route("/api/v2/schedules/{task}", axum::routing::delete(delete))
        .with_state(SchedulesService::new(repository))
}
fn actor(c: &RequestContext) -> Result<&ActorContext, AppError> {
    c.actor
        .as_ref()
        .ok_or_else(|| AppError::Unauthorized("sign-in required".into()))
}
async fn list(
    State(s): State<SchedulesService>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Vec<ScheduleResponse>>, ApiError> {
    Ok(Json(
        s.list(actor(&c)?)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}
async fn upsert(
    State(s): State<SchedulesService>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<UpsertRequest>,
) -> Result<Json<ScheduleResponse>, ApiError> {
    Ok(Json(
        s.upsert(
            actor(&c)?,
            &ScheduleInput {
                task: i.task,
                interval_seconds: i.interval_seconds,
                enabled: i.enabled,
                archive_days: i.archive_days,
            },
        )
        .await?
        .into(),
    ))
}
async fn delete(
    State(s): State<SchedulesService>,
    Extension(c): Extension<RequestContext>,
    Path(task): Path<String>,
) -> Result<axum::http::StatusCode, ApiError> {
    s.delete(actor(&c)?, &task).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
