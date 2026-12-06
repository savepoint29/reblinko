use crate::{ApiError, authenticated_account_id};
use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::{HeaderMap, HeaderValue, header},
    response::IntoResponse,
    routing::post,
};
use blinko_core::RequestContext;
use blinko_infra::attachments::direct_upload::{self, Initiate};
use sqlx::PgPool;
use uuid::Uuid;
pub fn router<S: Clone + Send + Sync + 'static>(pool: PgPool, limit: u64) -> Router<S> {
    Router::new()
        .route(
            "/api/v2/resources/upload-options",
            axum::routing::get(options),
        )
        .route("/api/v2/resources/direct-uploads", post(initiate))
        .route(
            "/api/v2/resources/direct-uploads/{id}/complete",
            post(complete),
        )
        .route(
            "/api/v2/resources/direct-uploads/{id}",
            axum::routing::delete(abort),
        )
        .with_state((pool, limit))
}
fn private_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h
}
async fn initiate(
    State((pool, limit)): State<(PgPool, u64)>,
    Extension(ctx): Extension<RequestContext>,
    Json(input): Json<Initiate>,
) -> Result<impl IntoResponse, ApiError> {
    let actor = authenticated_account_id(&ctx)?;
    Ok((
        private_headers(),
        Json(direct_upload::initiate(&pool, actor, input, limit).await?),
    ))
}
async fn complete(
    State((pool, _limit)): State<(PgPool, u64)>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let actor = authenticated_account_id(&ctx)?;
    Ok((
        private_headers(),
        Json(direct_upload::complete(&pool, actor, id).await?),
    ))
}
async fn abort(
    State((pool, _limit)): State<(PgPool, u64)>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let actor = authenticated_account_id(&ctx)?;
    direct_upload::abort(&pool, actor, id).await?;
    Ok((private_headers(), Json(serde_json::json!({"ok":true}))))
}

async fn options(
    State((pool, _limit)): State<(PgPool, u64)>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<impl IntoResponse, ApiError> {
    authenticated_account_id(&ctx)?;
    let profiles = blinko_infra::storage::load_profiles(&pool)
        .await?
        .into_iter()
        .filter(|p| p.direct_upload_enabled)
        .map(|p| serde_json::json!({"id":p.id,"bucket":p.bucket}))
        .collect::<Vec<_>>();
    Ok((
        private_headers(),
        Json(serde_json::json!({"profiles":profiles})),
    ))
}
