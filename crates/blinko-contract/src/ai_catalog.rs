//! Explicit secret-free projections and write-only catalog requests.
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiModelBudget {
    pub context_window: u64,
    pub default_output_tokens: u64,
    pub max_output_tokens: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiCatalogModel {
    pub id: String,
    pub provider_id: String,
    pub label: String,
    pub model: String,
    pub enabled: bool,
    pub budget: AiModelBudget,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiModelDefaults {
    pub chat: Option<String>,
    pub writing: Option<String>,
    pub notes: Option<String>,
}
#[derive(Serialize)]
pub struct AiCatalogProvider {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub timeout_ms: u64,
    pub has_api_key: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiCatalogProviderUpdate {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub timeout_ms: u64,
    pub api_key: Option<String>,
}
#[derive(Serialize)]
pub struct AiCatalogResponse {
    pub revision: i64,
    pub enabled: bool,
    pub providers: Vec<AiCatalogProvider>,
    pub models: Vec<AiCatalogModel>,
    pub defaults: AiModelDefaults,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiCatalogUpdate {
    pub expected_revision: i64,
    pub enabled: bool,
    pub providers: Vec<AiCatalogProviderUpdate>,
    pub models: Vec<AiCatalogModel>,
    pub defaults: AiModelDefaults,
}
#[derive(Serialize)]
pub struct AiAvailableModel {
    pub id: String,
    pub label: String,
    pub provider_name: String,
    pub budget: AiModelBudget,
}
#[derive(Serialize)]
pub struct AiModelsResponse {
    pub enabled: bool,
    pub models: Vec<AiAvailableModel>,
    pub defaults: AiModelDefaults,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AiModelSelection {
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub provider_name: String,
    pub model_label: String,
    pub model: String,
    pub protocol: String,
    pub configuration_revision: Option<i64>,
    pub budget: AiModelBudget,
}
