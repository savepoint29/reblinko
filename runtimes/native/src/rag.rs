//! RAG administration and retrieval.
//!
//! Both engines serve this surface. The router takes a [`DatabaseHandle`] rather than
//! a `PgPool`, because every route here has an embedded implementation: the config
//! tables (`rag_settings`, `rag_generations`), the rebuild lifecycle, the status
//! counters and the vector search all exist twice and agree on their semantics.
//!
//! The one rule worth stating: a rebuild writes a *new* generation and only promotes
//! it to `active_generation` when its scan finished and every note has a vector. That
//! is why `status` reports `desired` and `active` separately - an operator watching a
//! rebuild needs to see that queries are still being answered by the old index.
use crate::database_handle::DatabaseHandle;
use crate::{ApiError, authenticated_account_id, require_superadmin};
use axum::{
    Json, Router,
    extract::{Extension, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_contract::{ai::AiUsageEvent, api::ErrorResponse, rag::*};
use blinko_core::{
    AppError, AppResult, RequestContext,
    application::{
        ai::AiService,
        embedding::EmbeddingService,
        rag::{answer_request, validate_query},
    },
    domain::{
        ai::AiFinishReason,
        embedding::{EmbeddingError, EmbeddingRequest},
        rag::RagSource,
    },
};
use blinko_infra::{
    ai::OpenAiCompatibleProvider,
    rag::{config, rebuild},
};
use std::{sync::Arc, time::Duration};

pub fn router<S: Clone + Send + Sync + 'static>(database: DatabaseHandle) -> Router<S> {
    Router::new()
        .route("/api/v2/rag/config", get(read_config).put(update_config))
        .route("/api/v2/rag/status", get(status))
        .route("/api/v2/rag/rebuild", post(start))
        .route("/api/v2/rag/rebuild/resume", post(resume))
        .route("/api/v2/rag/rebuild/cancel", post(cancel))
        .route("/api/v2/rag/search", post(search))
        .route("/api/v2/rag/answer", post(answer))
        .with_state(database)
}

fn public(c: config::Config) -> RagConfigResponse {
    RagConfigResponse {
        enabled: c.enabled,
        protocol: c.protocol,
        base_url: c.base_url,
        model: c.model,
        dimensions: c.dimensions,
        timeout_ms: c.timeout_ms,
        has_api_key: !c.api_key.is_empty(),
        chunk_version: 1,
    }
}

async fn desired(database: &DatabaseHandle) -> AppResult<config::Config> {
    match database {
        DatabaseHandle::Postgres(pool) => config::desired(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::rag_config::desired(pool).await,
    }
}

async fn read_config(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<RagConfigResponse>, ApiError> {
    require_superadmin(&ctx)?;
    Ok(Json(public(desired(&database).await?)))
}

async fn update_config(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<RagConfigUpdate>, JsonRejection>,
) -> Result<Json<RagConfigResponse>, ApiError> {
    require_superadmin(&ctx)?;
    let Json(r) = input
        .map_err(|_| AppError::InvalidInput("invalid embedding configuration request".into()))?;
    let c = config::Config {
        enabled: r.enabled,
        protocol: r.protocol,
        base_url: r.base_url,
        model: r.model,
        api_key: String::new(),
        dimensions: r.dimensions,
        timeout_ms: r.timeout_ms,
    };
    let stored = match &database {
        DatabaseHandle::Postgres(pool) => config::update(pool, c, r.api_key).await,
        DatabaseHandle::Sqlite(pool) => {
            blinko_infra::sqlite::rag_config::update(pool, c, r.api_key).await
        }
    }?;
    Ok(Json(public(stored)))
}

/// `(notes, characters, estimated chunks)` over the embeddable library.
async fn coverage(database: &DatabaseHandle) -> AppResult<(i64, i64, i64)> {
    match database {
        DatabaseHandle::Postgres(pool) => rebuild::coverage(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::rag_lifecycle::coverage(pool).await,
    }
}

async fn status(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<RagStatusResponse>, ApiError> {
    require_superadmin(&ctx)?;
    let (total, chars, chunks) = coverage(&database).await?;
    let mut value = RagStatusResponse {
        active_generation: None,
        active_model: None,
        desired_generation: None,
        state: "unconfigured".into(),
        total_notes: total,
        input_characters: chars,
        estimated_chunks: chunks,
        indexed_notes: 0,
        completed: 0,
        pending: 0,
        failed: 0,
        scan_cursor: 0,
        scan_complete: false,
    };

    match &database {
        DatabaseHandle::Postgres(pool) => {
            let (desired, active): (Option<i64>, Option<i64>) = sqlx::query_as(
                "SELECT desired_generation,active_generation FROM rag_settings WHERE id=1",
            )
            .fetch_one(pool)
            .await
            .map_err(config::db)?;
            value.desired_generation = desired;
            value.active_generation = active;
            value.indexed_notes = sqlx::query_scalar(
                r#"SELECT count(DISTINCT e.note_id) FROM note_embeddings e
                     JOIN notes n ON n.id=e.note_id
                    WHERE e.generation_id=$1 AND e.revision=n.revision
                      AND NOT n."isRecycle" AND n."accountId" IS NOT NULL"#,
            )
            .bind(active)
            .fetch_one(pool)
            .await
            .map_err(config::db)?;
            if let Some(id) = active {
                value.active_model = Some(config::generation(pool, id).await?.model);
            }
            if let Some(id) = desired {
                let g = config::generation(pool, id).await?;
                value.state = g.state;
                value.scan_cursor = g.scan_cursor;
                value.scan_complete = g.scan_complete;
                let (done, pending, failed): (i64, i64, i64) = sqlx::query_as(
                    "SELECT count(*) FILTER(WHERE state='done'),count(*) FILTER(WHERE state='pending'),count(*) FILTER(WHERE state='failed') FROM rag_work WHERE generation_id=$1",
                )
                .bind(id)
                .fetch_one(pool)
                .await
                .map_err(config::db)?;
                value.completed = done;
                value.pending = pending;
                value.failed = failed;
            }
        }
        DatabaseHandle::Sqlite(pool) => {
            let snapshot = blinko_infra::sqlite::rag_config::status(pool).await?;
            value.desired_generation = snapshot.desired;
            value.active_generation = snapshot.active;
            value.state = snapshot.state;
            value.scan_cursor = snapshot.scan_cursor;
            value.scan_complete = snapshot.scan_complete;
            value.completed = snapshot.completed;
            value.pending = snapshot.pending;
            value.failed = snapshot.failed;
            value.indexed_notes = snapshot.indexed_notes;
            if let Some(id) = snapshot.active {
                value.active_model =
                    Some(blinko_infra::sqlite::rag::generation(pool, id).await?.model);
            }
        }
    }

    Ok(Json(value))
}

async fn start(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<RagRebuildResponse>, ApiError> {
    require_superadmin(&ctx)?;
    let generation_id = match &database {
        DatabaseHandle::Postgres(pool) => rebuild::start(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::rag_lifecycle::start(pool).await,
    }?;
    Ok(Json(RagRebuildResponse { generation_id }))
}

async fn resume(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<RagRebuildResponse>, ApiError> {
    require_superadmin(&ctx)?;
    let generation_id = match &database {
        DatabaseHandle::Postgres(pool) => rebuild::resume(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::rag_lifecycle::resume(pool).await,
    }?;
    Ok(Json(RagRebuildResponse { generation_id }))
}

async fn cancel(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<StatusCode, ApiError> {
    require_superadmin(&ctx)?;
    match &database {
        DatabaseHandle::Postgres(pool) => rebuild::cancel(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::rag_lifecycle::cancel(pool).await,
    }?;
    Ok(StatusCode::NO_CONTENT)
}

fn sources(values: Vec<RagSource>) -> Vec<RagSourceResponse> {
    values
        .into_iter()
        .map(|s| RagSourceResponse {
            citation: s.citation(),
            note_id: s.note_id,
            chunk_index: s.chunk_index,
            content: s.content,
            distance: s.distance,
        })
        .collect()
}

fn embedding_error(error: EmbeddingError) -> Response {
    let status = match error {
        EmbeddingError::InvalidInput => StatusCode::BAD_REQUEST,
        EmbeddingError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        EmbeddingError::Timeout => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    };
    (
        status,
        Json(ErrorResponse {
            error: error.to_string(),
        }),
    )
        .into_response()
}

async fn retrieve(
    database: &DatabaseHandle,
    ctx: &RequestContext,
    input: Result<Json<RagQueryRequest>, JsonRejection>,
) -> Result<(i64, String, Vec<RagSource>), Box<Response>> {
    let actor =
        authenticated_account_id(ctx).map_err(|e| Box::new(ApiError::from(e).into_response()))?;
    let Json(input) = input.map_err(|_| {
        Box::new(
            ApiError::from(AppError::InvalidInput("invalid retrieval request".into()))
                .into_response(),
        )
    })?;
    validate_query(&input.query, input.top_k)
        .map_err(|e| Box::new(ApiError::from(e).into_response()))?;
    let (id, found) = retrieve_owned(database, actor, &input.query, input.top_k).await?;
    Ok((id, input.query, found))
}

/// Retrieves note sources for a query, against whichever engine this deployment runs.
///
/// Both engines expose the same generation semantics and the same search port, so the
/// only engine-specific parts are the active-generation read and the repository
/// construction. Keeping them here means the callers (conversation runs, the query
/// route) cannot drift into being PostgreSQL-only.
pub(crate) async fn retrieve_owned(
    database: &DatabaseHandle,
    actor: i64,
    query: &str,
    top_k: usize,
) -> Result<(i64, Vec<RagSource>), Box<Response>> {
    let g = match database {
        DatabaseHandle::Postgres(pool) => config::active(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::rag::active(pool).await,
    }
    .map_err(|e| Box::new(ApiError::from(e).into_response()))?;
    let provider = g
        .provider()
        .map_err(|e| Box::new(ApiError::from(e).into_response()))?;
    let mut vectors = EmbeddingService::new(Arc::new(provider))
        .embed(EmbeddingRequest {
            model: g.model,
            dimensions: g.dimensions as usize,
            texts: vec![query.to_owned()],
        })
        .await
        .map_err(|e| Box::new(embedding_error(e)))?;
    let found = database
        .rag_repository()
        .search_owned(actor, g.id, &vectors.remove(0), top_k)
        .await
        .map_err(|e| Box::new(ApiError::from(e).into_response()))?;
    Ok((g.id, found))
}

async fn search(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<RagQueryRequest>, JsonRejection>,
) -> Response {
    match retrieve(&database, &ctx, input).await {
        Ok((id, _, values)) => Json(RagSearchResponse {
            generation_id: id,
            sources: sources(values),
        })
        .into_response(),
        Err(response) => *response,
    }
}

type ChatSelection = (
    blinko_infra::ai::config::ProviderConfig,
    blinko_core::domain::ai_catalog::ModelBudget,
    bool,
);

/// Chat provider for the answer route, resolved from whichever engine stores it.
///
/// The saved catalog wins over the legacy single-provider form, in that order, as the
/// PostgreSQL path always did: resolving it here rather than per engine keeps both
/// deployments answering with the same model.
async fn chat_provider(database: &DatabaseHandle) -> AppResult<ChatSelection> {
    if let Some(saved) = database.load_catalog_optional().await? {
        let resolved = blinko_infra::ai::catalog::resolve(
            &saved,
            blinko_core::domain::ai_catalog::AiFeature::Notes,
            None,
        )?;
        return Ok((resolved.provider, resolved.selection.budget, true));
    }
    let chat = database.load_provider_config().await?;
    if !chat.enabled {
        return Err(AppError::unavailable("AI", "AI is disabled"));
    }
    Ok((
        chat,
        blinko_core::domain::ai_catalog::ModelBudget::default(),
        false,
    ))
}

async fn answer(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<RagQueryRequest>, JsonRejection>,
) -> Response {
    let (id, query, values) = match retrieve(&database, &ctx, input).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    if values.is_empty() {
        return Json(RagAnswerResponse {
            generation_id: id,
            answer: "No matching notes are available in your current index.".into(),
            sources: vec![],
            usage: None,
            finish_reason: "stop".into(),
        })
        .into_response();
    }
    let (chat, model_budget, model_default) = match chat_provider(&database).await {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "Chat AI is unavailable".into(),
                }),
            )
                .into_response();
        }
    };
    let provider = match OpenAiCompatibleProvider::new(
        &chat.base_url,
        &chat.api_key,
        Duration::from_millis(chat.timeout_ms),
    ) {
        Ok(p) => p,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse {
                    error: "Chat AI is unavailable".into(),
                }),
            )
                .into_response();
        }
    };
    let mut request = answer_request(chat.model, &query, &values);
    request.request_id = Some(ctx.request_id);
    if model_default {
        request.max_output_tokens = None;
    }
    if blinko_core::application::ai_budget::apply_request_budget(&mut request, &model_budget)
        .is_err()
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "AI input exceeds selected model context or output budget".into(),
            }),
        )
            .into_response();
    }

    match AiService::new(Arc::new(provider)).complete(request).await {
        Ok(c) => Json(RagAnswerResponse {
            generation_id: id,
            answer: c.text,
            sources: sources(values),
            usage: c.usage.map(|u| AiUsageEvent {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                total_tokens: u.total_tokens,
            }),
            finish_reason: match c.finish_reason {
                AiFinishReason::Stop => "stop",
                AiFinishReason::Length => "length",
                AiFinishReason::ContentFiltered => "content_filter",
                _ => "other",
            }
            .into(),
        })
        .into_response(),
        Err(error) => {
            let status = match error {
                blinko_core::domain::ai::AiError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                blinko_core::domain::ai::AiError::RateLimited { .. } => {
                    StatusCode::TOO_MANY_REQUESTS
                }
                _ => StatusCode::BAD_GATEWAY,
            };
            (
                status,
                Json(ErrorResponse {
                    error: error.to_string(),
                }),
            )
                .into_response()
        }
    }
}
