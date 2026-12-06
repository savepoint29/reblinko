//! Public owner-only organization contract; contains no provider credentials.
use crate::ai_catalog::AiModelSelection;
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizationSettings {
    pub version: i64,
    pub automatic: bool,
    pub tags: bool,
    pub summary: bool,
    pub model_id: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizationGenerateRequest {
    pub model_id: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizationApplyRequest {
    pub version: i64,
    pub tags: Vec<String>,
    pub summary: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizationRejectRequest {
    pub version: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrganizationResult {
    pub tags: Vec<String>,
    pub summary: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrganizationSuggestion {
    pub id: String,
    pub version: i64,
    pub state: String,
    pub origin: String,
    pub result: Option<OrganizationResult>,
    pub model: Option<AiModelSelection>,
    pub error: Option<String>,
    pub created_at_millis: i64,
    pub tag_append_preview: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrganizationSummary {
    pub content: String,
    pub stale: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrganizationView {
    pub suggestion: Option<OrganizationSuggestion>,
    pub summary: Option<OrganizationSummary>,
}
