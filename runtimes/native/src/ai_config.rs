//! Administrator configuration endpoints; generation continues through shared AiService.
use crate::database_handle::DatabaseHandle;
use crate::{ApiError, require_superadmin};
use axum::{
    Json, Router,
    extract::{Extension, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_contract::ai::{AiConfigResponse, AiConfigUpdate, AiTestResponse};
use blinko_core::{
    RequestContext,
    application::ai::AiService,
    domain::ai::{AiError, AiMessage, AiRequest, AiRole},
};
use blinko_infra::ai::config::{self, ProviderConfig};
use std::{sync::Arc, time::Instant};
pub fn router<S: Clone + Send + Sync + 'static>(database: DatabaseHandle) -> Router<S> {
    Router::new()
        .route("/api/v2/ai/config", get(read).put(update))
        .route("/api/v2/ai/test", post(test))
        .with_state(database)
}

/// Provider configuration, read from whichever engine this router was built for.
async fn load_config(database: &DatabaseHandle) -> blinko_core::AppResult<ProviderConfig> {
    match database {
        DatabaseHandle::Postgres(pool) => config::load(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::catalog::load_legacy(pool).await,
    }
}

async fn update_config(
    database: &DatabaseHandle,
    config: ProviderConfig,
    key: Option<String>,
) -> blinko_core::AppResult<ProviderConfig> {
    match database {
        DatabaseHandle::Postgres(pool) => config::update(pool, config, key).await,
        DatabaseHandle::Sqlite(pool) => {
            blinko_infra::sqlite::catalog::update_legacy(pool, config, key).await
        }
    }
}

async fn load_catalog_optional(
    database: &DatabaseHandle,
) -> blinko_core::AppResult<Option<blinko_infra::ai::catalog::SavedCatalog>> {
    match database {
        DatabaseHandle::Postgres(pool) => blinko_infra::ai::catalog::load_optional(pool).await,
        DatabaseHandle::Sqlite(pool) => blinko_infra::sqlite::catalog::load_optional(pool).await,
    }
}

fn public(config: ProviderConfig) -> AiConfigResponse {
    AiConfigResponse {
        enabled: config.enabled,
        protocol: config.protocol,
        base_url: config.base_url,
        model: config.model,
        has_api_key: !config.api_key.is_empty(),
        timeout_ms: config.timeout_ms,
    }
}
async fn read(
    State(database): State<DatabaseHandle>,
    Extension(context): Extension<RequestContext>,
) -> Result<Json<AiConfigResponse>, ApiError> {
    require_superadmin(&context)?;
    Ok(Json(public(load_config(&database).await?)))
}
async fn update(
    State(database): State<DatabaseHandle>,
    Extension(context): Extension<RequestContext>,
    input: Result<Json<AiConfigUpdate>, JsonRejection>,
) -> Result<Json<AiConfigResponse>, ApiError> {
    require_superadmin(&context)?;
    let Json(input) = input.map_err(|_| {
        blinko_core::AppError::InvalidInput("invalid AI configuration request".into())
    })?;
    let config = ProviderConfig {
        enabled: input.enabled,
        protocol: input.protocol,
        base_url: input.base_url,
        model: input.model,
        api_key: String::new(),
        timeout_ms: input.timeout_ms,
    };
    Ok(Json(public(
        update_config(&database, config, input.api_key).await?,
    )))
}
async fn test(
    State(database): State<DatabaseHandle>,
    Extension(context): Extension<RequestContext>,
) -> Result<Response, ApiError> {
    require_superadmin(&context)?;
    if let Some(c) = load_catalog_optional(&database).await? {
        let id = c.definition.defaults.chat.ok_or_else(|| {
            blinko_core::AppError::InvalidInput("configure a model before testing".into())
        })?;
        return crate::ai_catalog::test_resolved(
            blinko_infra::ai::catalog::resolve_for_test(&c, id)?,
            context.request_id,
        )
        .await;
    }
    let config = load_config(&database).await?;
    let service = AiService::new(Arc::new(config.provider()?));
    let mut request = AiRequest::new(
        config.model,
        vec![AiMessage::text(AiRole::User, "Reply with OK.")],
    );
    request.max_output_tokens = Some(16);
    request.request_id = Some(context.request_id);
    request.validate().map_err(|_| {
        blinko_core::AppError::InvalidInput("configure a model before testing".into())
    })?;
    let started = Instant::now();
    match service.complete(request).await {
        Ok(_) => Ok(Json(AiTestResponse {
            success: true,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
        .into_response()),
        Err(error) => {
            let status = match error {
                AiError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
                AiError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_GATEWAY,
            };
            Ok((
                status,
                Json(blinko_contract::api::ErrorResponse {
                    error: error.to_string(),
                }),
            )
                .into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> ProviderConfig {
        ProviderConfig {
            enabled: true,
            protocol: "openai-compatible".to_owned(),
            base_url: "https://api.example.test/v1".to_owned(),
            model: "test-model".to_owned(),
            api_key: String::new(),
            timeout_ms: 30_000,
        }
    }

    /// The legacy provider form must keep working on SQLite, including the rule that
    /// omitting the key preserves the stored one instead of blanking it.
    #[tokio::test]
    async fn provider_config_round_trips_through_the_sqlite_backend() {
        let path = std::env::temp_dir().join(format!("blinko-config-{}.db", uuid::Uuid::new_v4()));
        let database =
            blinko_infra::sqlite::database::SqliteDatabase::open(path.to_string_lossy().as_ref())
                .await
                .expect("managed sqlite opens");
        blinko_infra::sqlite::catalog::initialize(database.pool())
            .await
            .expect("catalog initialises");
        let handle = DatabaseHandle::Sqlite(database.pool().clone());

        let updated = update_config(&handle, valid(), Some("sk-live".to_owned()))
            .await
            .expect("writes on sqlite");
        assert_eq!(updated.api_key, "sk-live");

        let reloaded = load_config(&handle).await.expect("reads on sqlite");
        assert!(reloaded.enabled);
        assert_eq!(reloaded.model, "test-model");
        assert_eq!(reloaded.protocol, "openai-compatible");
        assert_eq!(reloaded.api_key, "sk-live");

        // No new key supplied: the stored secret must survive the edit.
        let mut rename = valid();
        rename.model = "second-model".to_owned();
        let second = update_config(&handle, rename, None)
            .await
            .expect("updates without a key");
        assert_eq!(second.api_key, "sk-live");
        assert_eq!(second.model, "second-model");
        assert_eq!(
            load_config(&handle).await.expect("reloads").model,
            "second-model"
        );

        drop(database);
        let _ = std::fs::remove_file(&path);
    }
}
