use crate::{ApiError, AppState, authenticated_account_id};
use axum::{Json, Router, extract::State, routing::get};
use blinko_core::{RequestContext, application::configuration::ConfigurationService};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/config", get(list).put(update))
        .route("/api/v2/bootstrap", get(bootstrap))
}
fn service(state: &AppState) -> ConfigurationService {
    ConfigurationService::new(state.database.handle().configuration_repository())
}
#[derive(Serialize)]
struct ConfigResponse {
    values: Map<String, Value>,
}
#[derive(Serialize)]
struct BootstrapResponse {
    values: Map<String, Value>,
    needs_setup: bool,
    registration_allowed: bool,
}
#[derive(Deserialize)]
struct ConfigUpdate {
    key: String,
    value: Value,
}
async fn list(
    State(state): State<AppState>,
    axum::extract::Extension(ctx): axum::extract::Extension<RequestContext>,
) -> Result<Json<ConfigResponse>, ApiError> {
    authenticated_account_id(&ctx)?;
    Ok(Json(ConfigResponse {
        values: service(&state).list(&ctx).await?,
    }))
}
async fn bootstrap(State(state): State<AppState>) -> Result<Json<BootstrapResponse>, ApiError> {
    let ctx = RequestContext::anonymous(uuid::Uuid::new_v4());
    Ok(Json(BootstrapResponse {
        values: service(&state).list(&ctx).await?,
        needs_setup: state.setup.needs_setup().await?,
        registration_allowed: service(&state).registration_allowed().await?,
    }))
}
async fn update(
    State(state): State<AppState>,
    axum::extract::Extension(ctx): axum::extract::Extension<RequestContext>,
    Json(input): Json<ConfigUpdate>,
) -> Result<Json<ConfigResponse>, ApiError> {
    authenticated_account_id(&ctx)?;
    Ok(Json(ConfigResponse {
        values: service(&state)
            .update(&ctx, &input.key, input.value)
            .await?,
    }))
}
