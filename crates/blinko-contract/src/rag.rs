use crate::ai::AiUsageEvent;
use serde::{Deserialize, Serialize};
#[derive(Serialize)]
pub struct RagConfigResponse {
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub dimensions: i32,
    pub timeout_ms: i64,
    pub has_api_key: bool,
    pub chunk_version: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagConfigUpdate {
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub dimensions: i32,
    pub timeout_ms: i64,
    pub api_key: Option<String>,
}
#[derive(Serialize)]
pub struct RagStatusResponse {
    pub active_generation: Option<i64>,
    pub active_model: Option<String>,
    pub desired_generation: Option<i64>,
    pub state: String,
    pub total_notes: i64,
    pub input_characters: i64,
    pub estimated_chunks: i64,
    pub indexed_notes: i64,
    pub completed: i64,
    pub pending: i64,
    pub failed: i64,
    pub scan_cursor: i32,
    pub scan_complete: bool,
}
#[derive(Serialize)]
pub struct RagRebuildResponse {
    pub generation_id: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RagQueryRequest {
    pub query: String,
    #[serde(default = "default_limit")]
    pub top_k: usize,
}
fn default_limit() -> usize {
    5
}
#[derive(Serialize)]
pub struct RagSourceResponse {
    pub citation: String,
    pub note_id: i64,
    pub chunk_index: i32,
    pub content: String,
    pub distance: f64,
}
#[derive(Serialize)]
pub struct RagSearchResponse {
    pub generation_id: i64,
    pub sources: Vec<RagSourceResponse>,
}
#[derive(Serialize)]
pub struct RagAnswerResponse {
    pub generation_id: i64,
    pub answer: String,
    pub sources: Vec<RagSourceResponse>,
    pub usage: Option<AiUsageEvent>,
    pub finish_reason: String,
}
