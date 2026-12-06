use crate::ApiError;
use axum::{
    Json, Router,
    extract::{Extension, Path, Query, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_contract::operations::*;
use blinko_core::{
    ActorContext, AppError, RequestContext, application::operations::OperationsService,
    domain::operations::Operation,
};
use blinko_infra::operations::Repository;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
#[derive(Clone)]
struct Runtime {
    service: OperationsService,
    repository: Repository,
}
pub fn operations_root(storage: &str) -> std::path::PathBuf {
    std::env::var("BLINKO_OPERATIONS_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(format!("{storage}-operations")))
}
pub fn router<S: Clone + Send + Sync + 'static>(pool: PgPool) -> Router<S> {
    let storage = std::env::var("BLINKO_STORAGE_ROOT")
        .unwrap_or_else(|_| blinko_infra::storage::DEFAULT_LOCAL_STORAGE_ROOT.into());
    router_with_root(pool, operations_root(&storage))
}
/// Explicit private artifact root for isolated fixtures and embedders.
pub fn router_with_root<S: Clone + Send + Sync + 'static>(
    pool: PgPool,
    root: std::path::PathBuf,
) -> Router<S> {
    let repository = Repository::new(pool, root);
    let state = Runtime {
        service: OperationsService::new(Arc::new(repository.clone())),
        repository,
    };
    Router::new()
        .route("/api/v2/operations", get(list))
        .route("/api/v2/operations/import", post(import))
        .route("/api/v2/operations/export", post(export))
        .route("/api/v2/operations/backup", post(backup))
        .route("/api/v2/operations/{id}", get(detail).delete(cancel))
        .route("/api/v2/operations/{id}/download", get(download))
        .route("/api/v2/maintenance", get(maintenance))
        .route("/api/v2/transfers/preflight", post(preflight))
        .route("/api/v2/transfers/{id}/import", post(submit_preview))
        .route("/api/v2/transfers/export", post(transfer_export))
        .with_state(state)
}
fn actor(c: &RequestContext) -> Result<&ActorContext, AppError> {
    c.actor
        .as_ref()
        .ok_or_else(|| AppError::Unauthorized("sign-in required".into()))
}
fn response(o: Operation) -> OperationResponse {
    OperationResponse {
        id: o.id.to_string(),
        kind: o.kind,
        state: o.state,
        processed: o.processed,
        total: o.total,
        artifact: o.artifact,
        error_code: o.error_code,
    }
}
fn parse(s: &str) -> Result<Uuid, AppError> {
    Uuid::parse_str(s).map_err(|_| AppError::InvalidInput("invalid operation id".into()))
}
async fn list(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<OperationsResponse>, ApiError> {
    Ok(Json(OperationsResponse {
        operations: s
            .service
            .list(actor(&c)?)
            .await?
            .into_iter()
            .map(response)
            .collect(),
    }))
}
async fn detail(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<Json<OperationResponse>, ApiError> {
    Ok(Json(response(
        s.service.find(actor(&c)?, parse(&id)?).await?,
    )))
}
async fn import(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
    request: Request,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    let actor = actor(&c)?;
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        axum::body::to_bytes(request.into_body(), 8 * 1024 * 1024),
    )
    .await
    .map_err(|_| AppError::InvalidInput("import upload timed out".into()))?
    .map_err(|_| AppError::InvalidInput("import exceeds 8 MiB".into()))?;
    let preview = s
        .repository
        .preflight_json(actor.account_id, &bytes)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(response(
            s.service
                .submit_preview(actor, parse(&preview.preview_id)?)
                .await?,
        )),
    ))
}
async fn export(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(s.service.export(actor(&c)?).await?)),
    ))
}
async fn backup(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(s.service.backup(actor(&c)?).await?)),
    ))
}
async fn cancel(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.service.cancel(actor(&c)?, parse(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn download(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let op = s.service.find(actor(&c)?, parse(&id)?).await?;
    let (path, content_type) = s.repository.download(&op).await?;
    let extension = op
        .artifact
        .as_ref()
        .and_then(|a| a["name"].as_str())
        .and_then(|n| n.rsplit('.').next())
        .filter(|e| ["json", "zip", "md"].contains(e))
        .unwrap_or("json");
    stream_artifact(&op, path, content_type, extension).await
}

/// Streams a published artifact back as an attachment.
///
/// Shared by both engines so the headers - no-store, an attachment filename derived
/// from the operation id rather than a stored path - cannot drift between them.
async fn stream_artifact(
    op: &Operation,
    path: std::path::PathBuf,
    content_type: String,
    extension: &str,
) -> Result<Response, ApiError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| AppError::NotFound("artifact unavailable".into()))?;
    let body = axum::body::Body::from_stream(futures_util::stream::try_unfold(
        file,
        |mut file| async move {
            use tokio::io::AsyncReadExt;
            let mut bytes = vec![0; 65536];
            let n = file.read(&mut bytes).await?;
            if n == 0 {
                Ok::<_, std::io::Error>(None)
            } else {
                bytes.truncate(n);
                Ok(Some((bytes, file)))
            }
        },
    ));
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"blinko-{}.{}\"", op.id, extension),
            ),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        body,
    )
        .into_response())
}
async fn maintenance(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<MaintenanceResponse>, ApiError> {
    actor(&c)?;
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM maintenance_state WHERE owner_token IS NOT NULL AND expires_at>now())").fetch_one(&s.repository.pool).await.map_err(|_|AppError::unavailable("maintenance","status unavailable"))?;
    Ok(Json(MaintenanceResponse { active }))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PreflightQuery {
    format: String,
    filename: Option<String>,
}
async fn preflight(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
    Query(query): Query<PreflightQuery>,
    request: Request,
) -> Result<Json<ImportPreviewResponse>, ApiError> {
    let actor = actor(&c)?;
    if !["json", "markdown", "zip"].contains(&query.format.as_str()) {
        return Err(AppError::InvalidInput("unsupported transfer format".into()).into());
    }
    if query.filename.as_ref().is_some_and(|f| f.len() > 512) {
        return Err(AppError::InvalidInput("filename exceeds limit".into()).into());
    }
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        axum::body::to_bytes(
            request.into_body(),
            if query.format == "zip" {
                blinko_infra::operations::archive::MAX_COMPRESSED
            } else {
                blinko_infra::operations::transfer::MAX_JSON_BYTES
            },
        ),
    )
    .await
    .map_err(|_| AppError::InvalidInput("import upload timed out".into()))?
    .map_err(|_| {
        AppError::InvalidInput(if query.format == "zip" {
            "ZIP exceeds compressed 128 MiB".into()
        } else {
            "import exceeds 8 MiB".into()
        })
    })?;
    Ok(Json(
        s.repository
            .preflight_format(actor.account_id, &query.format, &bytes)
            .await?,
    ))
}
async fn submit_preview(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(
            s.service.submit_preview(actor(&c)?, parse(&id)?).await?,
        )),
    ))
}
async fn transfer_export(
    State(s): State<Runtime>,
    Extension(c): Extension<RequestContext>,
    Json(input): Json<TransferExportRequest>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(
            s.service
                .export_selection(
                    actor(&c)?,
                    &blinko_core::domain::operations::ExportSelection {
                        format: input.format,
                        note_ids: input.note_ids,
                    },
                )
                .await?,
        )),
    ))
}

/// The operations surface on the embedded engine.
///
/// What is mounted is what actually works, and the gaps say why rather than failing
/// halfway through:
///
/// - `backup.create` runs `VACUUM INTO` and publishes the database file.
/// - `import.notes` / `export.notes` handle JSON in both directions, through the same
///   preflight-then-submit flow as PostgreSQL.
/// - `zip` is refused with 503: it carries attachment bytes and depends on the
///   storage profile abstraction, which this engine does not have. Markdown export
///   works, Markdown *import* does not exist in either engine.
///
/// The artifact directory is the same one the job handler writes to
/// ([`operations_root`]), so a backup, an export or an import report produced by the
/// worker is downloadable from this router without sharing state.
#[derive(Clone)]
struct EmbeddedRuntime {
    service: OperationsService,
    repository: blinko_infra::sqlite::operations::Repository,
}

pub fn embedded_router<S: Clone + Send + Sync + 'static>(pool: sqlx::SqlitePool) -> Router<S> {
    let storage = std::env::var("BLINKO_STORAGE_ROOT")
        .unwrap_or_else(|_| blinko_infra::storage::DEFAULT_LOCAL_STORAGE_ROOT.into());
    embedded_router_with_root(pool, operations_root(&storage))
}

pub fn embedded_router_with_root<S: Clone + Send + Sync + 'static>(
    pool: sqlx::SqlitePool,
    root: std::path::PathBuf,
) -> Router<S> {
    let repository = blinko_infra::sqlite::operations::Repository::new(pool, root);
    let state = EmbeddedRuntime {
        service: OperationsService::new(Arc::new(repository.clone())),
        repository,
    };
    Router::new()
        .route("/api/v2/operations", get(embedded_list))
        .route("/api/v2/operations/backup", post(embedded_backup))
        .route(
            "/api/v2/operations/{id}",
            get(embedded_detail).delete(embedded_cancel),
        )
        .route("/api/v2/operations/{id}/download", get(embedded_download))
        .route("/api/v2/maintenance", get(embedded_maintenance))
        .route("/api/v2/operations/import", post(embedded_import))
        .route("/api/v2/operations/export", post(embedded_export))
        .route("/api/v2/transfers/preflight", post(embedded_preflight))
        .route("/api/v2/transfers/{id}/import", post(embedded_submit))
        .route("/api/v2/transfers/export", post(embedded_transfer_export))
        .with_state(state)
}

/// Reads a request body with the same limits PostgreSQL applies.
///
/// The timeout covers a client that opens the upload and then stops sending: without
/// it the handler would hold a connection until the socket dies, and an import is the
/// one route where the body can be eight megabytes.
async fn read_upload(request: Request) -> Result<axum::body::Bytes, ApiError> {
    Ok(tokio::time::timeout(
        std::time::Duration::from_secs(30),
        axum::body::to_bytes(
            request.into_body(),
            blinko_infra::sqlite::transfer::MAX_JSON_BYTES,
        ),
    )
    .await
    .map_err(|_| AppError::InvalidInput("import upload timed out".into()))?
    .map_err(|_| AppError::InvalidInput("import exceeds 8 MiB".into()))?)
}

/// Upload-and-import in one call, matching the PostgreSQL route of the same name.
async fn embedded_import(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
    request: Request,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    let actor = actor(&c)?;
    let body = read_upload(request).await?;
    let preview = s.repository.preflight_json(actor.account_id, &body).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(response(
            s.service
                .submit_preview(actor, parse(&preview.preview_id)?)
                .await?,
        )),
    ))
}

/// Exports every note as JSON, the convenience entry point PostgreSQL also offers.
async fn embedded_export(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(s.service.export(actor(&c)?).await?)),
    ))
}

async fn embedded_preflight(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
    Query(query): Query<PreflightQuery>,
    request: Request,
) -> Result<Json<ImportPreviewResponse>, ApiError> {
    let actor = actor(&c)?;
    if query.format != "json" {
        // Not a 400: the format is real and the route is mounted, this engine just
        // cannot carry attachment bytes. Saying which is which is the whole point.
        return Err(AppError::unavailable(
            "operations",
            "only json import is implemented for the embedded engine; ZIP carries              attachment bytes and needs the storage profile",
        )
        .into());
    }
    if query.filename.as_ref().is_some_and(|name| name.len() > 512) {
        return Err(AppError::InvalidInput("filename exceeds limit".into()).into());
    }
    let body = read_upload(request).await?;
    Ok(Json(
        s.repository.preflight_json(actor.account_id, &body).await?,
    ))
}

async fn embedded_submit(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(
            s.service.submit_preview(actor(&c)?, parse(&id)?).await?,
        )),
    ))
}

async fn embedded_transfer_export(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
    Json(input): Json<TransferExportRequest>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(
            s.service
                .export_selection(
                    actor(&c)?,
                    &blinko_core::domain::operations::ExportSelection {
                        format: input.format,
                        note_ids: input.note_ids,
                    },
                )
                .await?,
        )),
    ))
}

async fn embedded_list(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<OperationsResponse>, ApiError> {
    Ok(Json(OperationsResponse {
        operations: s
            .service
            .list(actor(&c)?)
            .await?
            .into_iter()
            .map(response)
            .collect(),
    }))
}

async fn embedded_detail(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<Json<OperationResponse>, ApiError> {
    Ok(Json(response(
        s.service.find(actor(&c)?, parse(&id)?).await?,
    )))
}

async fn embedded_backup(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
) -> Result<(StatusCode, Json<OperationResponse>), ApiError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(response(s.service.backup(actor(&c)?).await?)),
    ))
}

async fn embedded_cancel(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.service.cancel(actor(&c)?, parse(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn embedded_download(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let op = s.service.find(actor(&c)?, parse(&id)?).await?;
    let (path, content_type) = s.repository.download(&op).await?;
    // The extension is chosen from a fixed list rather than echoed from stored JSON:
    // the artifact name is data, and data does not belong in a header unvalidated.
    // `db` for a backup, `json` for an export or an import report, `md` for Markdown.
    let extension = op
        .artifact
        .as_ref()
        .and_then(|a| a["name"].as_str())
        .and_then(|n| n.rsplit('.').next())
        .filter(|e| ["db", "sqlite", "sqlite3", "json", "md"].contains(e))
        .unwrap_or("db");
    stream_artifact(&op, path, content_type, extension).await
}

async fn embedded_maintenance(
    State(s): State<EmbeddedRuntime>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<MaintenanceResponse>, ApiError> {
    actor(&c)?;
    Ok(Json(MaintenanceResponse {
        active: s.repository.maintenance_active().await?,
    }))
}
