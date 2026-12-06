//! Admin catalog writes and explicit secret-free signed-in projections.
use crate::database_handle::DatabaseHandle;
use crate::{ApiError, authenticated_account_id, require_superadmin};
use axum::{
    Json, Router,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_contract::{ai::AiTestResponse, ai_catalog::*};
use blinko_core::{
    AppError, AppResult, RequestContext,
    application::{ai::AiService, ai_budget::apply_request_budget},
    domain::{
        ai::{AiError, AiMessage, AiRequest, AiRole},
        ai_catalog::*,
    },
};
use blinko_infra::ai::catalog::{self, ResolvedModel, SavedCatalog};
use std::{collections::HashMap, sync::Arc, time::Instant};
use uuid::Uuid;
pub fn router<S: Clone + Send + Sync + 'static>(database: DatabaseHandle) -> Router<S> {
    Router::new()
        .route("/api/v2/ai/catalog", get(read).put(update))
        .route("/api/v2/ai/models", get(models))
        .route("/api/v2/ai/models/{id}/test", post(test))
        .with_state(database)
}
pub(crate) fn budget(b: ModelBudget) -> AiModelBudget {
    AiModelBudget {
        context_window: b.context_window,
        default_output_tokens: b.default_output_tokens,
        max_output_tokens: b.max_output_tokens,
    }
}
pub(crate) fn selection(s: &ModelSelection) -> AiModelSelection {
    AiModelSelection {
        provider_id: s.provider_id.map(|id| id.to_string()),
        model_id: s.model_id.map(|id| id.to_string()),
        provider_name: s.provider_name.clone(),
        model_label: s.model_label.clone(),
        model: s.model.clone(),
        protocol: s.protocol.clone(),
        configuration_revision: s.configuration_revision,
        budget: budget(s.budget),
    }
}
fn defaults(d: &AiDefaults) -> AiModelDefaults {
    AiModelDefaults {
        chat: d.chat.map(|id| id.to_string()),
        writing: d.writing.map(|id| id.to_string()),
        notes: d.notes.map(|id| id.to_string()),
    }
}

/// Reads the model catalog from whichever engine this router was built for.
///
/// Both sides expose the same operations over different pool types, so the dispatch
/// lives here instead of in each handler. A handler that forgets to go through this
/// would silently only ever work on PostgreSQL.
async fn load_catalog(database: &DatabaseHandle) -> blinko_core::AppResult<SavedCatalog> {
    match database {
        DatabaseHandle::Postgres(pool) => catalog::load(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::catalog::load(pool).await,
    }
}

async fn save_catalog(
    database: &DatabaseHandle,
    expected_revision: i64,
    definition: blinko_core::domain::ai_catalog::AiCatalog,
    keys: std::collections::HashMap<uuid::Uuid, Option<String>>,
) -> blinko_core::AppResult<SavedCatalog> {
    match database {
        DatabaseHandle::Postgres(pool) => {
            catalog::save_snapshot(pool, expected_revision, definition, keys).await
        }
        DatabaseHandle::Sqlite(pool) => {
            blinko_infra::sqlite::catalog::save_snapshot(pool, expected_revision, definition, keys)
                .await
        }
    }
}

fn public(c: &SavedCatalog) -> AiCatalogResponse {
    let d = &c.definition;
    AiCatalogResponse {
        revision: d.revision,
        enabled: d.enabled,
        providers: d
            .providers
            .iter()
            .map(|p| AiCatalogProvider {
                id: p.id.to_string(),
                name: p.name.clone(),
                enabled: p.enabled,
                protocol: p.protocol.clone(),
                base_url: p.base_url.clone(),
                timeout_ms: p.timeout_ms,
                has_api_key: c.has_api_key(p.id),
            })
            .collect(),
        models: d
            .models
            .iter()
            .map(|m| AiCatalogModel {
                id: m.id.to_string(),
                provider_id: m.provider_id.to_string(),
                label: m.label.clone(),
                model: m.model.clone(),
                enabled: m.enabled,
                budget: budget(m.budget),
            })
            .collect(),
        defaults: defaults(&d.defaults),
    }
}
fn invalid() -> AppError {
    AppError::InvalidInput("invalid AI catalog request".into())
}
fn id(s: &str) -> AppResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| invalid())
}
fn optional_id(s: Option<String>) -> AppResult<Option<Uuid>> {
    s.map(|s| id(&s)).transpose()
}
async fn read(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<AiCatalogResponse>, ApiError> {
    require_superadmin(&ctx)?;
    Ok(Json(public(&load_catalog(&database).await?)))
}
async fn update(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
    input: Result<Json<AiCatalogUpdate>, JsonRejection>,
) -> Result<Json<AiCatalogResponse>, ApiError> {
    require_superadmin(&ctx)?;
    let Json(input) = input.map_err(|_| invalid())?;
    let mut keys = HashMap::new();
    let providers = input
        .providers
        .into_iter()
        .map(|p| {
            let provider_id = id(&p.id)?;
            keys.insert(provider_id, p.api_key);
            Ok(AiProviderDefinition {
                id: provider_id,
                name: p.name,
                enabled: p.enabled,
                protocol: p.protocol,
                base_url: p.base_url,
                timeout_ms: p.timeout_ms,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let models = input
        .models
        .into_iter()
        .map(|m| {
            Ok(AiModelDefinition {
                id: id(&m.id)?,
                provider_id: id(&m.provider_id)?,
                label: m.label,
                model: m.model,
                enabled: m.enabled,
                budget: ModelBudget {
                    context_window: m.budget.context_window,
                    default_output_tokens: m.budget.default_output_tokens,
                    max_output_tokens: m.budget.max_output_tokens,
                },
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let definition = AiCatalog {
        revision: input.expected_revision,
        enabled: input.enabled,
        providers,
        models,
        defaults: AiDefaults {
            chat: optional_id(input.defaults.chat)?,
            writing: optional_id(input.defaults.writing)?,
            notes: optional_id(input.defaults.notes)?,
        },
    };
    let saved = save_catalog(&database, input.expected_revision, definition, keys).await?;
    Ok(Json(public(&saved)))
}
async fn models(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
) -> Result<Json<AiModelsResponse>, ApiError> {
    authenticated_account_id(&ctx)?;
    let c = load_catalog(&database).await?;
    let d = &c.definition;
    let models = if d.enabled {
        d.models
            .iter()
            .filter(|m| m.enabled && !m.model.trim().is_empty())
            .filter_map(|m| {
                d.providers
                    .iter()
                    .find(|p| p.id == m.provider_id && p.enabled)
                    .map(|p| AiAvailableModel {
                        id: m.id.to_string(),
                        label: m.label.clone(),
                        provider_name: p.name.clone(),
                        budget: budget(m.budget),
                    })
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let visible = |id: Option<Uuid>| {
        id.map(|id| id.to_string())
            .filter(|id| models.iter().any(|m| m.id == *id))
    };
    let defaults = AiModelDefaults {
        chat: visible(d.defaults.chat),
        writing: visible(d.defaults.writing),
        notes: visible(d.defaults.notes),
    };
    Ok(Json(AiModelsResponse {
        enabled: d.enabled,
        models,
        defaults,
    }))
}
async fn test(
    State(database): State<DatabaseHandle>,
    Extension(ctx): Extension<RequestContext>,
    Path(model_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_superadmin(&ctx)?;
    let c = load_catalog(&database).await?;
    test_resolved(catalog::resolve_for_test(&c, model_id)?, ctx.request_id).await
}
pub(crate) async fn test_resolved(
    resolved: ResolvedModel,
    request_id: Uuid,
) -> Result<Response, ApiError> {
    let service = AiService::new(Arc::new(resolved.provider.provider()?));
    let mut request = AiRequest::new(
        resolved.selection.model,
        vec![AiMessage::text(AiRole::User, "Reply with OK.")],
    );
    request.request_id = Some(request_id);
    request.max_output_tokens = Some(16.min(resolved.selection.budget.max_output_tokens));
    apply_request_budget(&mut request, &resolved.selection.budget)?;
    let started = Instant::now();
    match service.complete(request).await {
        Ok(_) => Ok(Json(AiTestResponse {
            success: true,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
        .into_response()),
        Err(e) => {
            let status = match e {
                AiError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
                AiError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_GATEWAY,
            };
            Ok((
                status,
                Json(blinko_contract::api::ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The point of this test is the dispatch, not the catalog: it proves the router's
    /// helpers reach a real SQLite database rather than assuming PostgreSQL.
    #[tokio::test]
    async fn catalog_reads_and_writes_through_the_sqlite_backend() {
        let path = std::env::temp_dir().join(format!("blinko-catalog-{}.db", uuid::Uuid::new_v4()));
        let database =
            blinko_infra::sqlite::database::SqliteDatabase::open(path.to_string_lossy().as_ref())
                .await
                .expect("managed sqlite opens");
        blinko_infra::sqlite::catalog::initialize(database.pool())
            .await
            .expect("catalog initialises");

        let handle = DatabaseHandle::Sqlite(database.pool().clone());
        let before = load_catalog(&handle).await.expect("loads on sqlite");
        let revision = before.definition.revision;

        let saved = save_catalog(
            &handle,
            revision,
            before.definition.clone(),
            std::collections::HashMap::new(),
        )
        .await
        .expect("saves on sqlite");
        assert_eq!(saved.definition.revision, revision + 1);

        let after = load_catalog(&handle).await.expect("reloads on sqlite");
        assert_eq!(after.definition.revision, revision + 1);

        drop(database);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn handle_exposes_only_its_own_engine() {
        // A router must never be able to grab the wrong engine by accident.
        let postgres = DatabaseHandle::Postgres(
            sqlx::PgPool::connect_lazy("postgres://x/y").expect("lazy pool"),
        );
        assert!(postgres.postgres().is_some());
        assert!(postgres.sqlite().is_none());
        assert_eq!(postgres.engine(), "postgres");
    }
}
