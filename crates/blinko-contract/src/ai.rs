//! Public AI HTTP input and normalized SSE payloads, independent of core/provider wire types.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AiChatRole {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiChatMessage {
    pub role: AiChatRole,
    pub content: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiChatStreamRequest {
    pub messages: Vec<AiChatMessage>,
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u64>,
}

#[derive(Serialize)]
pub struct AiStartEvent {
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::ai_catalog::AiModelSelection>,
}

#[derive(Serialize)]
pub struct AiTextEvent {
    pub text: String,
}

#[derive(Serialize)]
pub struct AiUsageEvent {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Serialize)]
pub struct AiDoneEvent {
    pub finish_reason: &'static str,
}

#[derive(Serialize)]
pub struct AiErrorEvent {
    pub code: &'static str,
    pub message: String,
    pub retry_after_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AiWritingAction {
    Rewrite,
    Continue,
    Shorten,
    Expand,
    Summarize,
    Translate,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiWriteStreamRequest {
    pub action: AiWritingAction,
    pub text: String,
    pub target_language: Option<String>,
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u64>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiSummarizeRequest {
    pub text: String,
    pub max_output_tokens: Option<u64>,
}
#[derive(Serialize)]
pub struct AiSummaryResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::ai_catalog::AiModelSelection>,
    pub text: String,
    pub usage: Option<AiUsageEvent>,
    pub finish_reason: &'static str,
}

/// Secret-free active configuration.
#[derive(Serialize)]
pub struct AiConfigResponse {
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub has_api_key: bool,
    pub timeout_ms: u64,
}
/// Omitted/null api_key preserves it; empty string explicitly clears it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiConfigUpdate {
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub timeout_ms: u64,
}
#[derive(Serialize)]
pub struct AiTestResponse {
    pub success: bool,
    pub latency_ms: u64,
}
