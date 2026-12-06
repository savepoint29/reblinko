//! Owner-only commands. Restricted-token rejection also applies in root middleware.
use crate::{ApiError, authenticated_account_id};
use axum::{
    Json, Router,
    extract::{Extension, Path, State, rejection::JsonRejection},
    routing::{get, post},
};
use blinko_core::{AppError, RequestContext};
use blinko_infra::organization::{ApplyRequest, OrganizationStore, OrganizationView, Settings};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;
pub fn router<S: Clone + Send + Sync + 'static>(store: Arc<dyn OrganizationStore>) -> Router<S> {
    Router::new()
        .route(
            "/api/v2/ai/organization/settings",
            get(settings).put(save_settings),
        )
        .route("/api/v2/notes/{id}/organization", get(read).post(generate))
        .route(
            "/api/v2/notes/{id}/organization/{suggestion}/apply",
            post(apply),
        )
        .route(
            "/api/v2/notes/{id}/organization/{suggestion}/reject",
            post(reject),
        )
        .with_state(store)
}
fn account(ctx: &RequestContext) -> Result<i32, ApiError> {
    positive(authenticated_account_id(ctx)?)
}
fn positive(id: i64) -> Result<i32, ApiError> {
    i32::try_from(id)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid().into())
}
fn invalid() -> AppError {
    AppError::InvalidInput("invalid organization command".into())
}
fn body<T>(input: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    input.map(|Json(v)| v).map_err(|_| invalid().into())
}
async fn settings(
    State(store): State<Arc<dyn OrganizationStore>>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<Settings>, ApiError> {
    Ok(Json(store.settings(account(&ctx)?).await?))
}
async fn save_settings(
    State(store): State<Arc<dyn OrganizationStore>>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<Settings>, JsonRejection>,
) -> Result<Json<Settings>, ApiError> {
    let owner = account(&ctx)?;
    Ok(Json(store.save_settings(owner, body(input)?).await?))
}
async fn read(
    State(store): State<Arc<dyn OrganizationStore>>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<OrganizationView>, ApiError> {
    Ok(Json(store.get(account(&ctx)?, positive(id)?).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Generate {
    model_id: Option<Uuid>,
}
async fn generate(
    State(store): State<Arc<dyn OrganizationStore>>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<i64>,
    input: Result<Json<Generate>, JsonRejection>,
) -> Result<Json<OrganizationView>, ApiError> {
    let owner = account(&ctx)?;
    let input = body(input)?;
    Ok(Json(
        store.generate(owner, positive(id)?, input.model_id).await?,
    ))
}
async fn apply(
    State(store): State<Arc<dyn OrganizationStore>>,
    Extension(ctx): Extension<RequestContext>,
    Path((id, suggestion)): Path<(i64, String)>,
    input: Result<Json<ApplyRequest>, JsonRejection>,
) -> Result<Json<OrganizationView>, ApiError> {
    let owner = account(&ctx)?;
    let suggestion = Uuid::parse_str(&suggestion).map_err(|_| invalid())?;
    Ok(Json(
        store
            .apply(owner, positive(id)?, suggestion, body(input)?)
            .await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reject {
    version: i64,
}
async fn reject(
    State(store): State<Arc<dyn OrganizationStore>>,
    Extension(ctx): Extension<RequestContext>,
    Path((id, suggestion)): Path<(i64, String)>,
    input: Result<Json<Reject>, JsonRejection>,
) -> Result<Json<OrganizationView>, ApiError> {
    let owner = account(&ctx)?;
    let suggestion = Uuid::parse_str(&suggestion).map_err(|_| invalid())?;
    Ok(Json(
        store
            .reject(owner, positive(id)?, suggestion, body(input)?.version)
            .await?,
    ))
}
