mod attachment_order;
pub mod conversations;
pub mod database_handle;
pub mod runtime_database;
pub use database_handle::DatabaseHandle;
pub use runtime_database::RuntimeDatabase;
mod direct_upload;
mod plugins;
mod public_resources;
mod resource_transfers;

use std::sync::Arc;

pub mod accounts;
pub mod ai;
pub mod ai_catalog;
pub mod ai_config;
pub mod background;
pub mod configuration;
pub mod job_status;

/// Every job handler the embedded engine can actually run.
///
/// This lives here rather than in `main` so a test can call the same function the
/// binary calls. The kind list is the contract: it is what the startup warning
/// prints, and the reason a missing registration is a functional bug rather than a
/// log line. `embedding.upsert` was exactly that bug - the handler existed and was
/// unit-tested, the runtime never registered it, so a SQLite deployment queued
/// embeddings and let them die on their final attempt.
pub async fn register_embedded_job_handlers(
    registry: &mut blinko_infra::worker::JobHandlerRegistry,
    pool: sqlx::SqlitePool,
    operations_root: std::path::PathBuf,
    database: DatabaseHandle,
    storage: Arc<dyn blinko_core::ports::storage::ObjectStorage>,
) -> blinko_core::AppResult<()> {
    blinko_infra::sqlite::organization::register(registry, pool.clone())?;
    // The rebuild kind is registered too: the generation scan is only reachable if
    // the queue can dispatch it, and leaving it pending would stall every rebuild.
    blinko_infra::sqlite::rag_jobs::register(
        registry,
        Arc::new(blinko_infra::sqlite::rag_jobs::SqliteEmbeddingJobHandler::openai(pool.clone())),
    )?;
    webhook::register_webhook_job_handler(registry, database, std::time::Duration::from_secs(10))?;
    // Without this the schedule can be created and will then enqueue a job of a kind
    // nobody claims, which dies on its final attempt instead of archiving anything.
    blinko_infra::sqlite::schedules_management::register(registry, pool.clone())?;
    // Deleting a note already writes `delete_pending` and an attachment job in the
    // same transaction here; without this the job had no claimer and the file stayed
    // on disk forever.
    blinko_infra::sqlite::attachment_jobs::register(registry, pool.clone(), storage)?;
    blinko_infra::sqlite::operations::register(registry, pool, operations_root).await
}
mod knowledge;
mod legacy_facade;
pub mod mcp;
pub mod mcp_client;
pub mod media_resources;
mod note_batch;
pub mod note_products;
pub mod oauth;
pub mod operations;
pub mod organization;
mod product_reports;
mod public_shares;
pub mod rag;
pub mod resources;
pub mod runtime;
pub mod schedules_management;
pub mod storage_config;
mod two_factor;
pub mod web;
pub mod webhook;

use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, FromRequestParts, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_contract::{
    OPENAPI_JSON,
    api::{
        AttachmentResponse, AuthUser, CreateNoteRequest, ErrorResponse, HealthResponse,
        LoginRequest, LoginResponse, NoteListRequest, NoteListResponse, NoteResponse,
        ProfileResponse, ReadinessResponse, SetupInitializeRequest, SetupStatusResponse,
        UpdateNoteRequest, UpdateWebhookConfigRequest, WebhookConfigResponse,
    },
};
use blinko_core::{
    AppError, PlatformCapabilities, RequestContext,
    application::{
        attachments::AttachmentService,
        auth::{AuthService, LoginResult},
        comments::CommentService,
        notes::NoteService,
        references::ReferenceService,
        setup::SetupService,
        share::ShareService,
        tags::TagService,
    },
    domain::{
        attachment::{Attachment, AttachmentUpload},
        note::{
            NewNote, Note, NoteListQuery, NoteOrderDirection, NotePatch, NoteRelations,
            NoteTimeOrder,
        },
    },
    ports::storage::StorageStream,
};
use futures_util::StreamExt;
use serde::Deserialize;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

#[derive(Clone)]
pub struct AppServices {
    auth: Arc<AuthService>,
    attachments: Arc<AttachmentService>,
    comments: Arc<CommentService>,
    notes: Arc<NoteService>,
    references: Arc<ReferenceService>,
    shares: Arc<ShareService>,
    tags: Arc<TagService>,
}

impl AppServices {
    #[must_use]
    pub fn new(
        auth: Arc<AuthService>,
        attachments: Arc<AttachmentService>,
        comments: Arc<CommentService>,
        notes: Arc<NoteService>,
        references: Arc<ReferenceService>,
        shares: Arc<ShareService>,
        tags: Arc<TagService>,
    ) -> Self {
        Self {
            auth,
            attachments,
            comments,
            notes,
            references,
            shares,
            tags,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    ai: Option<ai::AiRuntime>,
    /// Present only when a one-shot background executor is configured. `None` makes
    /// the internal drain route answer 404 rather than pretend the platform runs work.
    background: Option<Arc<background::BackgroundExecutor>>,
    background_token: Option<String>,
    database: RuntimeDatabase,
    capabilities: PlatformCapabilities,
    service_name: String,
    auth: Arc<AuthService>,
    attachments: Arc<AttachmentService>,
    comments: Arc<CommentService>,
    notes: Arc<NoteService>,
    references: Arc<ReferenceService>,
    shares: Arc<ShareService>,
    tags: Arc<TagService>,
    setup: Arc<SetupService>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AppState")
            .field("database", &self.database)
            .field("capabilities", &self.capabilities)
            .field("service_name", &self.service_name)
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// The PostgreSQL pool, or an explicit error when this deployment has none.
    ///
    /// Routes that still need PostgreSQL call this instead of reaching into the handle,
    /// so a SQLite deployment answers "not implemented for this backend" rather than
    /// panicking or, worse, silently answering from the wrong engine.
    pub fn postgres(&self) -> blinko_core::AppResult<&sqlx::PgPool> {
        self.database.postgres_pool().ok_or_else(|| {
            blinko_core::AppError::unavailable(
                "database",
                "this endpoint is not implemented for the configured database",
            )
        })
    }

    #[must_use]
    pub fn with_ai(mut self, runtime: ai::AiRuntime) -> Self {
        self.ai = Some(runtime);
        self
    }

    /// Enables `POST /api/v2/internal/background-once`.
    ///
    /// Both pieces are required: an executor without a token would expose the route
    /// unauthenticated, and a token without an executor would answer 401 for a route
    /// that cannot do anything.
    #[must_use]
    pub fn with_background(
        mut self,
        executor: background::BackgroundExecutor,
        token: impl Into<String>,
    ) -> Self {
        self.background = Some(Arc::new(executor));
        self.background_token = Some(token.into());
        self
    }

    /// The executor and token, or `None` when the route is disabled.
    #[must_use]
    pub fn background_executor(&self) -> Option<(&background::BackgroundExecutor, &str)> {
        match (&self.background, &self.background_token) {
            (Some(executor), Some(token)) => Some((executor.as_ref(), token.as_str())),
            _ => None,
        }
    }

    #[must_use]
    pub fn new(
        database: RuntimeDatabase,
        capabilities: PlatformCapabilities,
        service_name: impl Into<String>,
        services: AppServices,
        setup: Arc<SetupService>,
    ) -> Self {
        Self {
            database,
            ai: None,
            background: None,
            background_token: None,
            capabilities,
            service_name: service_name.into(),
            auth: services.auth,
            attachments: services.attachments,
            comments: services.comments,
            notes: services.notes,
            references: services.references,
            shares: services.shares,
            tags: services.tags,
            setup,
        }
    }
}

pub fn build_router(state: AppState) -> Router {
    build_router_with_web(state, web::WebAssets::Disabled)
}

/// Mounts a PostgreSQL-only router only when this deployment has a PostgreSQL pool.
///
/// The alternative - mounting it on SQLite and failing at request time - would turn a
/// missing domain into a 500 with a database error in it.
fn when_postgres<F>(pool: &Option<sqlx::PgPool>, build: F) -> Router<AppState>
where
    F: FnOnce(sqlx::PgPool) -> Router<AppState>,
{
    match pool {
        Some(pool) => build(pool.clone()),
        None => Router::new(),
    }
}

pub fn build_router_with_web(state: AppState, web_assets: web::WebAssets) -> Router {
    let middleware_state = state.clone();
    let attachment_storage = state.attachments.object_storage();
    let database = state.database.handle();
    let postgres = state.database.postgres_pool().cloned();
    if postgres.is_none() {
        // Say exactly which surfaces are missing rather than letting a caller discover
        // it as a 404. Nothing here is silently degraded: the route is not mounted.
        tracing::warn!(
            engine = state.database.engine(),
            unavailable = "storage configuration, direct upload, resource transfers",
            "PostgreSQL-only routes are not mounted on this backend"
        );
    }

    let router = Router::new()
        .route("/healthz", get(liveness))
        .route("/api/v2/setup/status", get(setup_status))
        .route("/api/v2/setup/initialize", post(initialize_setup))
        .route("/readyz", get(readiness))
        .route("/api/v2/openapi.json", get(openapi))
        .merge(match state.ai.clone() {
            // A pinned runtime wins; otherwise resolve from the stored catalog, which
            // both engines now serve.
            Some(runtime) => ai::router(Some(runtime)),
            None => ai::saved_router(database.clone()),
        })
        .merge(ai_config::router(database.clone()))
        .merge(ai_catalog::router(database.clone()))
        .merge(organization::router(database.organization_store()))
        .merge(when_postgres(&postgres, storage_config::router))
        .merge(when_postgres(&postgres, |pool| {
            direct_upload::router(pool, attachment_storage.max_object_bytes().unwrap_or(0))
        }))
        .merge(when_postgres(&postgres, |pool| {
            resource_transfers::router(pool, attachment_storage)
        }))
        .merge(public_resources::router())
        .merge(storage_config::resources())
        .merge(rag::router(database.clone()))
        .merge(conversations::router(
            database.conversation_repository(),
            database.clone(),
        ))
        .merge(agent::router(database.clone()))
        .merge(mcp::router(state.notes.clone(), state.comments.clone()))
        .merge(mcp_client::router(database.clone()))
        // Operations exist on both engines, but not the same subset: on the embedded
        // engine only backups can be produced, so its router serves those routes and
        // answers the portability ones with a reason.
        .merge(match &postgres {
            Some(pool) => operations::router(pool.clone()),
            None => operations::embedded_router(
                state
                    .database
                    .sqlite_pool()
                    .expect("an embedded operations router implies an embedded database")
                    .clone(),
            ),
        })
        .merge(job_status::router(database.job_status_repository()))
        .route("/api/v2/auth/login", post(login))
        .route("/api/v2/auth/api-token", post(api_token_login))
        .route("/api/v2/auth/profile", get(profile))
        .route("/api/v2/auth/logout", post(logout))
        .merge(two_factor::router())
        .merge(plugins::router(database.clone()))
        .route("/api/v2/webhooks/status", get(webhook_status))
        .route(
            "/api/v2/webhooks/config",
            axum::routing::put(update_webhook),
        )
        .route("/api/v2/notes", get(list_notes).post(create_note))
        .route(
            "/api/v2/notes/{note_id}",
            get(get_note).patch(update_note).delete(delete_note),
        )
        .route("/api/v2/notes/{note_id}/trash", post(trash_note))
        .route("/api/v2/resources", post(upload_resource))
        .route(
            "/api/v2/resources/{resource_id}",
            get(get_resource).delete(delete_resource),
        )
        .route(
            "/api/v2/resources/{resource_id}/content",
            get(get_resource_content),
        )
        .route(
            "/api/v2/notes/{note_id}/attachments",
            get(list_note_attachments),
        )
        .merge(note_products::router())
        .merge(note_batch::router())
        .merge(product_reports::router())
        .merge(attachment_order::router())
        .merge(schedules_management::router(database.clone()))
        .merge(public_shares::router())
        .merge(resources::router())
        .merge(media_resources::router())
        .merge(accounts::router())
        .merge(oauth::router())
        .merge(configuration::router())
        .merge(knowledge::router())
        .merge(legacy_facade::router())
        .merge(background::router());

    let router = if web_assets.is_enabled() {
        let web_assets = Arc::new(web_assets);
        router.fallback(move |uri: axum::http::Uri| {
            let web_assets = Arc::clone(&web_assets);
            async move { web_assets.serve(uri).await }
        })
    } else {
        router
    };

    router
        .with_state(state)
        .layer(TraceLayer::new_for_http().make_span_with(|request: &Request| { tracing::info_span!("http_request", method = %request.method(), path = %request.uri().path()) }))
        .layer(middleware::from_fn_with_state(
            middleware_state,
            attach_request_context,
        ))
}

async fn setup_status(
    State(state): State<AppState>,
) -> Result<Json<SetupStatusResponse>, ApiError> {
    Ok(Json(SetupStatusResponse {
        needs_setup: state.setup.needs_setup().await?,
    }))
}

async fn initialize_setup(
    State(state): State<AppState>,
    Json(request): Json<SetupInitializeRequest>,
) -> Result<(StatusCode, Json<LoginResponse>), ApiError> {
    state
        .setup
        .initialize_first_admin(&request.name, &request.password)
        .await?;
    let result = state
        .auth
        .login_session(request.name.trim(), &request.password)
        .await?;
    Ok((StatusCode::CREATED, Json(login_response(result))))
}

#[derive(Debug, Deserialize)]
struct UploadResourceQuery {
    name: String,
    #[serde(rename = "type")]
    attachment_type: Option<String>,
    note_id: Option<i64>,
}

async fn upload_resource(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Query(query): Query<UploadResourceQuery>,
    request: Request,
) -> Result<(StatusCode, Json<AttachmentResponse>), ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let expected_size = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let stream = request.into_body().into_data_stream().map(|chunk| {
        chunk.map_err(|error| AppError::unavailable("http request body", error.to_string()))
    });
    let attachment = state
        .attachments
        .upload(
            account_id,
            &AttachmentUpload {
                name: query.name,
                attachment_type: query
                    .attachment_type
                    .unwrap_or_else(|| "application/octet-stream".to_owned()),
                note_id: query.note_id,
                expected_size,
                metadata: None,
            },
            Box::pin(stream) as StorageStream,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(attachment_response(attachment))))
}

async fn get_resource(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Path(resource_id): Path<i64>,
) -> Result<Json<AttachmentResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    Ok(Json(attachment_response(
        state.attachments.metadata(account_id, resource_id).await?,
    )))
}

async fn list_note_attachments(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Path(note_id): Path<i64>,
) -> Result<Json<Vec<AttachmentResponse>>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let items = state
        .attachments
        .list_for_note(account_id, note_id)
        .await?
        .into_iter()
        .map(attachment_response)
        .collect();
    Ok(Json(items))
}

async fn get_resource_content(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Path(resource_id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let attachment = state
        .attachments
        .readable_metadata(account_id, resource_id)
        .await?;
    let total: u64 = attachment
        .size
        .parse()
        .map_err(|_| ApiError::BadRequest("invalid resource size".into()))?;
    let range = match legacy_facade::parse_range_header(headers.get(header::RANGE), total) {
        Ok(range) => range,
        Err(()) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total}"))
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?,
            );
            return Ok(response);
        }
    };
    let (attachment, object) = state
        .attachments
        .content_range(account_id, resource_id, range)
        .await?;
    let mut response = Response::new(Body::from_stream(object.body));
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Authorization"));
    let size = range.map_or(object.metadata.size, |r| r.end_inclusive - r.start + 1);
    if let Some(r) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {}-{}/{total}", r.start, r.end_inclusive))
                .map_err(|e| ApiError::BadRequest(e.to_string()))?,
        );
    }
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&size.to_string())
            .map_err(|e| ApiError::BadRequest(e.to_string()))?,
    );
    if let Ok(content_type) = HeaderValue::from_str(&attachment.attachment_type) {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    resources::apply_attachment_security_headers(
        response.headers_mut(),
        &attachment.name,
        &attachment.attachment_type,
        false,
    );
    Ok(response)
}

async fn delete_resource(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Path(resource_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    state.attachments.delete(account_id, resource_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn attachment_response(attachment: Attachment) -> AttachmentResponse {
    AttachmentResponse {
        id: attachment.id,
        is_share: attachment.is_share,
        share_password: attachment.share_password,
        name: attachment.name,
        path: attachment.path,
        size: attachment.size,
        attachment_type: attachment.attachment_type,
        note_id: attachment.note_id,
        account_id: attachment.account_id,
        sort_order: attachment.sort_order,
        created_at_millis: attachment.created_at_millis,
        updated_at_millis: attachment.updated_at_millis,
        prefix_path: attachment.prefix_path,
        depth: attachment.depth,
        metadata: attachment.metadata,
    }
}

async fn liveness(
    State(state): State<AppState>,
    Extension(_context): Extension<RequestContext>,
) -> Json<HealthResponse> {
    Json(HealthResponse::ok(state.service_name))
}

async fn readiness(State(state): State<AppState>) -> Response {
    let platform = state.capabilities.runtime.to_owned();

    match state.database.ready().await {
        Ok(()) => (StatusCode::OK, Json(ReadinessResponse::ready(platform))).into_response(),
        Err(error) => {
            tracing::warn!(%error, "readiness check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ReadinessResponse::database_unavailable(platform)),
            )
                .into_response()
        }
    }
}

async fn openapi() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], OPENAPI_JSON)
}

async fn login(
    State(state): State<AppState>,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let (account, requires_two_factor) = state
        .auth
        .verify_first_factor(&request.name, &request.password)
        .await?;
    if requires_two_factor {
        let handle = state.database.handle();
        let challenge =
            two_factor::create_challenge(&handle, account.id, account.auth_version).await?;
        return Ok(Json(LoginResponse {
            user: auth_user(account),
            token: String::new(),
            requires_two_factor: true,
            challenge: Some(challenge.challenge),
            expires_at_millis: Some(challenge.expires_at_millis),
        }));
    }
    let result = state.auth.issue_session_for_account(&account)?;
    Ok(Json(login_response(result)))
}

async fn api_token_login(
    State(state): State<AppState>,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let result = state
        .auth
        .login_api_token(&request.name, &request.password)
        .await?;
    Ok(Json(login_response(result)))
}

async fn profile(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
) -> Result<Json<ProfileResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let account = state.auth.profile(account_id).await?;

    Ok(Json(ProfileResponse {
        user: auth_user(account),
    }))
}

async fn logout() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn webhook_status(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
) -> Result<Json<WebhookConfigResponse>, ApiError> {
    require_superadmin(&context)?;
    let config = state.database.handle().load_webhook_config().await?;
    let has_secret = config.has_secret();
    Ok(Json(WebhookConfigResponse {
        endpoint: config.endpoint,
        enabled: config.enabled,
        has_secret,
    }))
}

async fn update_webhook(
    State(state): State<AppState>,
    AuthenticatedContext(context): AuthenticatedContext,
    Json(request): Json<UpdateWebhookConfigRequest>,
) -> Result<Json<WebhookConfigResponse>, ApiError> {
    require_superadmin(&context)?;
    let config = state
        .database
        .handle()
        .update_webhook_config(request.endpoint, request.secret, request.enabled)
        .await?;
    let has_secret = config.has_secret();
    Ok(Json(WebhookConfigResponse {
        endpoint: config.endpoint,
        enabled: config.enabled,
        has_secret,
    }))
}

async fn list_notes(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Query(request): Query<NoteListRequest>,
) -> Result<Json<NoteListResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let query = note_list_query(&request)?;
    let page = query.normalized_page();
    let size = query.normalized_size();
    let items = state
        .notes
        .list(account_id, &query)
        .await?
        .into_iter()
        .map(|n| {
            let mut dto = note_response(n);
            if dto.account_id != Some(account_id) {
                dto.share_password.clear();
            }
            dto
        })
        .collect();

    Ok(Json(NoteListResponse { items, page, size }))
}

async fn get_note(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Path(note_id): Path<i64>,
) -> Result<Json<NoteResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let note = state.notes.detail(account_id, note_id).await?;
    let mut response = note_response(note);
    if response.account_id != Some(account_id) {
        response.share_password.clear();
    }
    Ok(Json(response))
}

async fn create_note(
    State(state): State<AppState>,
    AuthenticatedContext(context): AuthenticatedContext,
    Json(request): Json<CreateNoteRequest>,
) -> Result<(StatusCode, Json<NoteResponse>), ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let note = state
        .notes
        .create_with_relations(
            account_id,
            &NewNote {
                created_at_millis: request.created_at_millis,
                updated_at_millis: request.updated_at_millis,
                content: request.content,
                note_type: request.note_type,
                is_share: request.is_share,
                is_top: request.is_top,
                metadata: request.metadata,
                sort_order: request.sort_order,
            },
            &NoteRelations {
                references: request.references,
                attachment_paths: request.attachment_paths,
            },
        )
        .await?;

    Ok((StatusCode::CREATED, Json(note_response(note))))
}

async fn update_note(
    State(state): State<AppState>,
    AuthenticatedContext(context): AuthenticatedContext,
    Path(note_id): Path<i64>,
    Json(request): Json<UpdateNoteRequest>,
) -> Result<Json<NoteResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let note = state
        .notes
        .update_with_relations(
            account_id,
            note_id,
            &NotePatch {
                created_at_millis: request.created_at_millis,
                updated_at_millis: request.updated_at_millis,
                content: request.content,
                note_type: request.note_type,
                is_archived: request.is_archived,
                is_recycle: request.is_recycle,
                is_share: request.is_share,
                is_top: request.is_top,
                is_reviewed: request.is_reviewed,
                metadata: request.metadata,
                sort_order: request.sort_order,
            },
            &NoteRelations {
                references: request.references,
                attachment_paths: request.attachment_paths,
            },
        )
        .await?;

    let mut dto = note_response(note);
    if dto.account_id != Some(account_id) {
        dto.share_password.clear();
    }
    Ok(Json(dto))
}

async fn trash_note(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Path(note_id): Path<i64>,
) -> Result<Json<NoteResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let note = state.notes.trash(account_id, note_id).await?;
    Ok(Json(note_response(note)))
}

async fn delete_note(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Path(note_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    state.notes.delete(account_id, note_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn attach_request_context(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
        .unwrap_or_else(Uuid::new_v4);

    let api_response = request.uri().path().starts_with("/api/");
    let path = request.uri().path();
    let exempt = matches!(path, "/healthz" | "/readyz" | "/api/v2/maintenance")
        || request.method() == axum::http::Method::GET && path.starts_with("/api/v2/operations")
        || request.method() == axum::http::Method::DELETE
            && path.starts_with("/api/v2/mcp-client/runs/");
    let guard = if exempt {
        None
    } else {
        match state.database.enter_shared().await {
            Ok(Some(guard)) => Some(guard),
            // Writes are paused for a restore; that is a retryable state, not a fault.
            Ok(None) => {
                return ApiError::from(blinko_core::AppError::unavailable(
                    "database",
                    "writes are paused for maintenance",
                ))
                .into_response();
            }
            Err(error) => return ApiError::from(error).into_response(),
        }
    };
    let actor = bearer_token(&request).map(|token| (token, state.auth.clone()));

    let mut permissions = mcp::TokenPermissions::default();
    let context = if let Some((token, auth)) = actor {
        match auth.authenticate_token_with_permissions(token).await {
            Ok((account, scopes)) => {
                request
                    .extensions_mut()
                    .insert(media_resources::AuthenticatedVersion(account.auth_version));
                permissions.0 = scopes;
                RequestContext::authenticated(request_id, account.id, account.role)
            }
            Err(error) => {
                tracing::debug!(%error, "ignoring invalid bearer token for request context");
                RequestContext::anonymous(request_id)
            }
        }
    } else {
        RequestContext::anonymous(request_id)
    };

    request.extensions_mut().insert(context);
    request.extensions_mut().insert(permissions);

    let scoped_route = matches!(
        request.uri().path(),
        "/mcp" | "/api/mcp" | "/sse" | "/messages" | "/api/v2/mcp/status"
    );
    // Only MCP currently checks scopes per operation. Fail closed everywhere
    // else rather than let a restricted token bypass its tool authorization.
    let mut response = if request
        .extensions()
        .get::<mcp::TokenPermissions>()
        .is_some_and(|permissions| permissions.0.is_some())
        && !scoped_route
    {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error":"Scoped tokens are currently supported only by MCP"})),
        )
            .into_response()
    } else {
        next.run(request).await
    };
    let header_value =
        HeaderValue::from_str(&request_id.to_string()).expect("UUID is a valid header value");
    response.headers_mut().insert("x-request-id", header_value);
    if api_response
        && !response
            .headers()
            .contains_key(axum::http::header::CACHE_CONTROL)
    {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
    }

    if let Some(guard) = guard {
        let (parts, body) = response.into_parts();
        let stream = body.into_data_stream();
        let stream =
            futures_util::stream::unfold((stream, guard), |(mut stream, guard)| async move {
                use futures_util::StreamExt;
                stream.next().await.map(|chunk| (chunk, (stream, guard)))
            });
        response = Response::from_parts(parts, axum::body::Body::from_stream(stream));
    }
    response
}

fn bearer_token(request: &Request) -> Option<&str> {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
}

fn require_superadmin(context: &RequestContext) -> Result<(), AppError> {
    let actor = context
        .actor
        .as_ref()
        .ok_or_else(|| AppError::Unauthorized("authentication required".to_owned()))?;
    if actor.role != "superadmin" {
        return Err(AppError::Forbidden("superadmin role required".to_owned()));
    }
    Ok(())
}

/// Extracts an authenticated [`RequestContext`] during request-parts extraction,
/// before body extractors such as `axum::Json` run, so unauthenticated requests
/// fail with `401 Unauthorized` even when the body or `Content-Type` is malformed.
pub(crate) struct AuthenticatedContext(pub(crate) RequestContext);

impl<S: Send + Sync> FromRequestParts<S> for AuthenticatedContext {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let context = parts
            .extensions
            .get::<RequestContext>()
            .cloned()
            .ok_or_else(|| AppError::Unauthorized("authentication required".to_owned()))?;
        if context.actor.is_none() {
            return Err(AppError::Unauthorized("authentication required".to_owned()).into());
        }
        Ok(Self(context))
    }
}

fn authenticated_account_id(context: &RequestContext) -> Result<i64, AppError> {
    context
        .actor
        .as_ref()
        .map(|actor| actor.account_id)
        .ok_or_else(|| AppError::Unauthorized("authentication required".to_owned()))
}

fn note_list_query(request: &NoteListRequest) -> Result<NoteListQuery, ApiError> {
    let direction = match request.direction.as_deref().unwrap_or("desc") {
        "asc" => NoteOrderDirection::Asc,
        "desc" => NoteOrderDirection::Desc,
        value => {
            return Err(ApiError::BadRequest(format!(
                "invalid direction '{value}', expected asc or desc"
            )));
        }
    };
    let time_order = match request.time_order.as_deref().unwrap_or("updated_at") {
        "created_at" => NoteTimeOrder::CreatedAt,
        "updated_at" => NoteTimeOrder::UpdatedAt,
        value => {
            return Err(ApiError::BadRequest(format!(
                "invalid time_order '{value}', expected created_at or updated_at"
            )));
        }
    };

    Ok(NoteListQuery {
        page: request.page.unwrap_or(1),
        size: request.size.unwrap_or(30),
        note_type: request.note_type,
        is_archived: Some(request.is_archived.unwrap_or(false)),
        is_recycle: request.is_recycle.unwrap_or(false),
        direction,
        time_order,
        search_text: request.search_text.clone(),
        tag_id: request.tag_id,
        without_tag: request.without_tag.unwrap_or(false),
        with_file: request.with_file.unwrap_or(false),
        with_link: request.with_link.unwrap_or(false),
        has_todo: request.has_todo.unwrap_or(false),
        start_date: request.start_date.clone(),
        end_date: request.end_date.clone(),
        is_share: request.is_share,
    })
}

fn login_response(result: LoginResult) -> LoginResponse {
    LoginResponse {
        user: auth_user(result.account),
        token: result.token,
        requires_two_factor: false,
        challenge: None,
        expires_at_millis: None,
    }
}

fn auth_user(account: blinko_core::domain::account::Account) -> AuthUser {
    AuthUser {
        id: account.id,
        name: account.name,
        role: account.role,
        nickname: account.nickname,
        image: account.image,
    }
}

fn note_response(note: Note) -> NoteResponse {
    NoteResponse {
        id: note.id,
        note_type: note.note_type,
        content: note.content,
        is_archived: note.is_archived,
        is_recycle: note.is_recycle,
        is_share: note.is_share,
        is_top: note.is_top,
        is_reviewed: note.is_reviewed,
        share_password: note.share_password,
        share_encrypted_url: note.share_encrypted_url,
        share_expiry_millis: note.share_expiry_millis,
        share_max_view: note.share_max_view,
        share_view_count: note.share_view_count,
        metadata: note.metadata,
        account_id: note.account_id,
        sort_order: note.sort_order,
        created_at_millis: note.created_at_millis,
        updated_at_millis: note.updated_at_millis,
    }
}

#[derive(Debug)]
enum ApiError {
    App(AppError),
    BadRequest(String),
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::App(AppError::Unauthorized(message)) => (StatusCode::UNAUTHORIZED, message),
            Self::App(AppError::Forbidden(message)) => (StatusCode::FORBIDDEN, message),
            Self::App(AppError::Conflict(message)) => (StatusCode::CONFLICT, message),
            Self::App(AppError::InvalidInput(message)) => (StatusCode::BAD_REQUEST, message),
            Self::App(AppError::NotFound(message)) => (StatusCode::NOT_FOUND, message),
            Self::App(AppError::Configuration(message)) => {
                (StatusCode::INTERNAL_SERVER_ERROR, message)
            }
            Self::App(AppError::Unavailable { component, message }) => (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("{component} is unavailable: {message}"),
            ),
            Self::App(AppError::Internal(message)) => (StatusCode::INTERNAL_SERVER_ERROR, message),
        };

        (status, Json(ErrorResponse { error: message })).into_response()
    }
}

pub mod agent;
