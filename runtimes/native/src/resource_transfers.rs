use crate::{ApiError, authenticated_account_id, require_superadmin};
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use blinko_core::{RequestContext, ports::storage::ObjectStorage};
use blinko_infra::resource_transfers;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
#[derive(Clone)]
struct TransferState {
    pool: PgPool,
    storage: Arc<dyn ObjectStorage>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    ids: Vec<i64>,
    target_profile: String,
    #[serde(default)]
    confirm: bool,
}
pub fn router<S: Clone + Send + Sync + 'static>(
    pool: PgPool,
    storage: Arc<dyn ObjectStorage>,
) -> Router<S> {
    Router::new()
        .route("/api/v2/resources/transfers/preview", post(preview))
        .route("/api/v2/resources/transfers", post(enqueue))
        .route("/api/v2/resources/transfers/{id}", get(status))
        .route("/api/v2/resources/transfers/{id}/retry", post(retry))
        .with_state(TransferState { pool, storage })
}
async fn preview(
    State(s): State<TransferState>,
    Extension(c): Extension<RequestContext>,
    Json(r): Json<Request>,
) -> Result<Json<resource_transfers::TransferPlan>, ApiError> {
    require_superadmin(&c)?;
    let storage = s
        .storage
        .snapshot()
        .await?
        .unwrap_or_else(|| s.storage.clone());
    Ok(Json(
        resource_transfers::preview(
            &s.pool,
            storage.as_ref(),
            authenticated_account_id(&c)?,
            &r.ids,
            &r.target_profile,
        )
        .await?,
    ))
}
async fn enqueue(
    State(s): State<TransferState>,
    Extension(c): Extension<RequestContext>,
    version: Option<Extension<crate::media_resources::AuthenticatedVersion>>,
    Json(r): Json<Request>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    require_superadmin(&c)?;
    let storage = s
        .storage
        .snapshot()
        .await?
        .unwrap_or_else(|| s.storage.clone());
    let id = resource_transfers::enqueue(
        &s.pool,
        storage.as_ref(),
        authenticated_account_id(&c)?,
        &r.ids,
        &r.target_profile,
        r.confirm,
        version
            .ok_or_else(|| {
                blinko_core::AppError::Unauthorized(
                    "authenticated credential version required".into(),
                )
            })?
            .0
            .0,
    )
    .await?;
    Ok((axum::http::StatusCode::ACCEPTED, Json(json!({"id":id}))))
}
async fn status(
    State(s): State<TransferState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&c)?;
    Ok(Json(
        resource_transfers::status(&s.pool, authenticated_account_id(&c)?, id).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryRequest {
    confirm: bool,
}
async fn retry(
    State(s): State<TransferState>,
    Extension(c): Extension<RequestContext>,
    version: Option<Extension<crate::media_resources::AuthenticatedVersion>>,
    Path(id): Path<i64>,
    Json(r): Json<RetryRequest>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&c)?;
    resource_transfers::retry(
        &s.pool,
        authenticated_account_id(&c)?,
        id,
        version
            .ok_or_else(|| {
                blinko_core::AppError::Unauthorized(
                    "authenticated credential version required".into(),
                )
            })?
            .0
            .0,
        r.confirm,
    )
    .await?;
    Ok(Json(json!({"id":id,"state":"pending"})))
}
