mod stream;
use crate::database_handle::DatabaseHandle;
use crate::{ApiError, authenticated_account_id};
use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    routing::{get, post},
};
use blinko_contract::conversations::*;
use blinko_core::{
    AppError, RequestContext, domain::conversations::*,
    ports::conversations::ConversationRepository,
};
use std::sync::Arc;
use uuid::Uuid;

/// Router state: the repository plus the engine handle.
///
/// Run preparation reads the model catalog, and that read is engine-specific, so the
/// handle has to travel with the repository. Passing only the repository would leave
/// the stream path hard-wired to PostgreSQL through its pool field.
#[derive(Clone)]
pub struct ConversationState {
    pub repository: Arc<dyn ConversationRepository>,
    pub database: DatabaseHandle,
}
pub fn router<S: Clone + Send + Sync + 'static>(
    repository: Arc<dyn ConversationRepository>,
    database: DatabaseHandle,
) -> Router<S> {
    Router::new()
        .route("/api/v2/ai/conversations", get(list).post(create))
        .route(
            "/api/v2/ai/conversations/{id}",
            get(detail).patch(rename).delete(delete),
        )
        .route("/api/v2/ai/conversations/{id}/messages", get(messages))
        .route("/api/v2/ai/conversations/{id}/runs", post(create_run))
        .route("/api/v2/ai/runs/{id}", get(get_run))
        .route("/api/v2/ai/runs/{id}/stream", post(stream::stream_run))
        .route("/api/v2/ai/runs/{id}/cancel", post(cancel))
        .with_state(ConversationState {
            repository,
            database,
        })
}
async fn list(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Query(q): Query<ConversationPageQuery>,
) -> Result<Json<ConversationPage>, ApiError> {
    Ok(Json(
        repository
            .list(
                authenticated_account_id(&c)?,
                q.cursor,
                q.limit.unwrap_or(50),
            )
            .await?,
    ))
}
async fn create(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Json(q): Json<CreateConversationRequest>,
) -> Result<Json<Conversation>, ApiError> {
    let mode = match q.mode.as_str() {
        "chat" => ConversationMode::Chat,
        "notes" => ConversationMode::Notes,
        _ => return Err(AppError::InvalidInput("invalid conversation mode".into()).into()),
    };
    Ok(Json(
        repository
            .create(authenticated_account_id(&c)?, mode, q.title)
            .await?,
    ))
}
async fn detail(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<Conversation>, ApiError> {
    Ok(Json(
        repository.get(authenticated_account_id(&c)?, id).await?,
    ))
}
async fn rename(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    Json(q): Json<RenameConversationRequest>,
) -> Result<Json<Conversation>, ApiError> {
    Ok(Json(
        repository
            .rename(
                authenticated_account_id(&c)?,
                id,
                q.expected_version,
                q.title,
            )
            .await?,
    ))
}
async fn delete(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    Json(q): Json<DeleteConversationRequest>,
) -> Result<axum::http::StatusCode, ApiError> {
    repository
        .delete(authenticated_account_id(&c)?, id, q.expected_version)
        .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
async fn messages(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    Query(q): Query<ConversationPageQuery>,
) -> Result<Json<MessagePage>, ApiError> {
    Ok(Json(
        repository
            .messages(
                authenticated_account_id(&c)?,
                id,
                q.cursor,
                q.limit.unwrap_or(100),
            )
            .await?,
    ))
}
async fn create_run(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    Json(q): Json<CreateRunInput>,
) -> Result<Json<StoredRun>, ApiError> {
    Ok(Json(
        repository
            .create_run(authenticated_account_id(&c)?, id, q)
            .await?,
    ))
}
async fn get_run(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<StoredRun>, ApiError> {
    Ok(Json(
        repository
            .get_run(authenticated_account_id(&c)?, id)
            .await?,
    ))
}
async fn cancel(
    State(ConversationState { repository, .. }): State<ConversationState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<StoredRun>, ApiError> {
    Ok(Json(
        repository.cancel(authenticated_account_id(&c)?, id).await?,
    ))
}
