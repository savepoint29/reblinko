//! Secret-free Agent HTTP projections. Private provider/session objects are never DTOs.
use crate::ai_catalog::AiModelSelection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRemoteToolRef {
    pub server_id: i64,
    #[serde(default)]
    pub revision: i64,
    pub name: String,
    pub fingerprint: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AgentToolSelection {
    pub builtin: Vec<String>,
    pub remote: Vec<AgentRemoteToolRef>,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AgentGenerationParameters {
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgentRunRequest {
    #[serde(default)]
    pub capabilities_version: Option<u8>,
    #[serde(default)]
    pub timezone: Option<String>,
    pub run_id: String,
    pub text: String,
    pub expected_version: i64,
    pub model_id: Option<String>,
    #[serde(default)]
    pub parameters: AgentGenerationParameters,
    pub tools: AgentToolSelection,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgentConversationRequest {
    pub title: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDecisionRequest {
    pub expected_version: i64,
    pub decision: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentToolSource {
    Builtin,
    Remote {
        server_id: i64,
        revision: i64,
        fingerprint: String,
        #[serde(default)]
        server_name: String,
        #[serde(default)]
        server_url: String,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentToolDefinition {
    pub alias: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub effect: String,
    pub source: AgentToolSource,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentNoteTarget {
    pub note_id: i64,
    pub content: String,
    pub content_hash: String,
    pub updated_at_millis: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentToolOutcome {
    pub content: String,
    pub is_error: bool,
    pub certainty: String,
    pub source_note_ids: Vec<i64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentStepResponse {
    pub id: String,
    pub run_id: String,
    pub sequence: i64,
    pub round: u8,
    pub call_id: String,
    pub alias: String,
    pub name: String,
    pub source: AgentToolSource,
    pub effect: String,
    pub arguments: Value,
    pub target_snapshot: Option<AgentNoteTarget>,
    pub version: i64,
    pub state: String,
    pub result: Option<AgentToolOutcome>,
    pub error: Option<String>,
    pub approval_expires_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRunSnapshot {
    pub selection: Option<AiModelSelection>,
    pub model: String,
    pub protocol: String,
    pub id: String,
    pub conversation_id: String,
    pub status: String,
    pub user_message_id: String,
    pub assistant_message_id: String,
    pub claimed: bool,
    pub cancel_requested: bool,
    pub created_at: String,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentCounters {
    pub model_rounds: u8,
    pub tool_calls: u8,
    pub text_bytes: u64,
    pub reasoning_bytes: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRunResponse {
    pub capabilities_version: u8,
    pub timezone: Option<String>,
    pub server_time: String,
    pub source_status: String,
    pub run: AgentRunSnapshot,
    pub phase: String,
    pub tools: Vec<AgentToolDefinition>,
    pub counters: AgentCounters,
    pub deadline_at: String,
}
#[derive(Serialize)]
pub struct AgentToolsResponse {
    pub capabilities_version: u8,
    pub builtin: Vec<AgentToolDefinition>,
    pub remote: Vec<AgentToolDefinition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentAnswerRequest {
    pub request_id: String,
    pub expected_version: i64,
    pub answer: String,
}
