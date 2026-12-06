//! Administrator-only configuration; credential fields are write-only.
use crate::{ApiError, AppState, authenticated_account_id, require_superadmin};
use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use blinko_core::{AppError, RequestContext};
use blinko_infra::storage::{self, S3Profile};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
pub fn router<S: Clone + Send + Sync + 'static>(pool: PgPool) -> Router<S> {
    Router::new()
        .route("/api/v2/storage/config", get(read).put(update))
        .route("/api/v2/storage/templates", get(templates))
        .route("/api/v2/storage/management", get(management))
        .route("/api/v2/storage/probes/{id}/cleanup", post(cleanup_probe))
        .route("/api/v2/storage/default", axum::routing::put(default))
        .route("/api/v2/storage/test/{id}", post(test))
        .with_state(pool)
}
async fn read(
    State(pool): State<PgPool>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&ctx)?;
    Ok(Json(
        json!({"profiles":storage::load_profiles(&pool).await?.iter().map(S3Profile::safe_view).collect::<Vec<_>>(),"default_profile":storage::default_profile(&pool).await?,"restart_required":false}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    id: String,
    endpoint: String,
    bucket: String,
    region: String,
    #[serde(default)]
    upload_prefix: String,
    #[serde(default)]
    r2: bool,
    #[serde(default)]
    vendor: storage::StorageVendor,
    #[serde(default)]
    addressing_style: storage::AddressingStyle,
    public_cdn_origin: Option<String>,
    #[serde(default)]
    direct_upload_enabled: bool,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
}
async fn update(
    State(pool): State<PgPool>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<Update>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&ctx)?;
    let Json(input) =
        input.map_err(|_| AppError::InvalidInput("invalid storage configuration".into()))?;
    let old = storage::load_profiles(&pool)
        .await?
        .into_iter()
        .find(|p| p.id == input.id);
    let profile = S3Profile {
        vendor: input.vendor,
        addressing_style: input.addressing_style,
        public_cdn_origin: input.public_cdn_origin,
        direct_upload_enabled: input.direct_upload_enabled,
        id: input.id,
        endpoint: input.endpoint,
        bucket: input.bucket,
        region: input.region,
        upload_prefix: input.upload_prefix,
        r2: input.r2,
        access_key_id: input.access_key_id.unwrap_or_else(|| {
            old.as_ref()
                .map(|p| p.access_key_id.clone())
                .unwrap_or_default()
        }),
        secret_access_key: input.secret_access_key.unwrap_or_else(|| {
            old.as_ref()
                .map(|p| p.secret_access_key.clone())
                .unwrap_or_default()
        }),
    };
    profile
        .validate()
        .map_err(|error| AppError::InvalidInput(error.to_string()))?;
    // Construct the SDK adapter before committing; this performs no network I/O.
    profile.build(104857600)?;
    storage::save_profile(&pool, &profile).await?;
    Ok(Json(profile.safe_view()))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultUpdate {
    default_profile: Option<String>,
}
async fn default(
    State(pool): State<PgPool>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<DefaultUpdate>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&ctx)?;
    let Json(input) =
        input.map_err(|_| AppError::InvalidInput("invalid storage default".into()))?;
    storage::set_default(&pool, input.default_profile.as_deref()).await?;
    Ok(Json(
        json!({"default_profile":input.default_profile,"restart_required":false}),
    ))
}
async fn test(
    State(pool): State<PgPool>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&ctx)?;
    let profile = storage::load_profiles(&pool)
        .await?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| AppError::NotFound("storage profile not found".into()))?;
    Ok(Json(storage::probe(&pool, &profile).await?))
}
async fn templates(Extension(ctx): Extension<RequestContext>) -> Result<Json<Value>, ApiError> {
    require_superadmin(&ctx)?;
    Ok(Json(storage::vendor_templates()))
}
#[derive(Deserialize)]
struct ManagementQuery {
    profile: Option<String>,
    limit: Option<i64>,
}
async fn management(
    State(pool): State<PgPool>,
    Extension(ctx): Extension<RequestContext>,
    Query(q): Query<ManagementQuery>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&ctx)?;
    Ok(Json(
        storage::management(&pool, q.profile.as_deref(), q.limit.unwrap_or(100)).await?,
    ))
}
#[derive(Default, Deserialize)]
pub struct RemoteQuery {
    token: Option<String>,
}
pub fn resources() -> Router<AppState> {
    Router::new()
        .route("/api/s3file/{*key}", get(legacy_content))
        .route("/api/storage/{profile}/{*key}", get(profile_content))
}
async fn profile_content(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path((profile, key)): Path<(String, String)>,
    Query(q): Query<RemoteQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve(
        state,
        ctx,
        format!("/api/storage/{profile}/{key}"),
        q,
        headers,
    )
    .await
}
async fn legacy_content(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(key): Path<String>,
    Query(q): Query<RemoteQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve(state, ctx, format!("/api/s3file/{key}"), q, headers).await
}
async fn serve(
    state: AppState,
    ctx: RequestContext,
    path: String,
    q: RemoteQuery,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // Preserve legacy token URLs for old authenticated clients. Public resources
    // use the native ticket endpoint, which validates expiry/password/view limits.
    let account = if let Some(token) = q.token {
        state.auth.authenticate_token(&token).await?.id
    } else {
        authenticated_account_id(&ctx)?
    };
    let (a, initial) = state.attachments.content_by_path(account, &path).await?;
    let total = initial.metadata.size;
    let range = crate::legacy_facade::parse_range_header(headers.get(header::RANGE), total)
        .map_err(|_| AppError::InvalidInput("invalid object range".into()))?;
    let object = if let Some(range) = range {
        drop(initial);
        state
            .attachments
            .content_by_path_range(account, &path, Some(range))
            .await?
            .1
    } else {
        initial
    };
    let response_size = range
        .map(|r| r.end_inclusive - r.start + 1)
        .unwrap_or(total);
    let mut res = Response::new(Body::from_stream(object.body));
    if let Some(range) = range {
        *res.status_mut() = StatusCode::PARTIAL_CONTENT;
        res.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!(
                "bytes {}-{}/{total}",
                range.start, range.end_inclusive
            ))
            .map_err(|_| AppError::Internal("invalid range header".into()))?,
        );
    }
    res.headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    res.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&response_size.to_string())
            .map_err(|_| AppError::Internal("invalid object size".into()))?,
    );
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Ok(mime) = HeaderValue::from_str(&a.attachment_type) {
        res.headers_mut().insert(header::CONTENT_TYPE, mime);
    }
    Ok(res)
}

async fn cleanup_probe(
    State(pool): State<PgPool>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<uuid::Uuid>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&ctx)?;
    Ok(Json(storage::cleanup_probe(&pool, id).await?))
}
