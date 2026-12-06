use super::ai_catalog::ModelSelection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversationMode {
    Chat,
    Notes,
    Agent,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}
impl RunStatus {
    pub fn is_running(self) -> bool {
        self == Self::Running
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Conversation {
    pub id: Uuid,
    pub title: String,
    pub mode: ConversationMode,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredMessage {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub selection: Option<ModelSelection>,
    pub id: Uuid,
    pub conversation_id: Uuid,
    pub sequence: i64,
    pub role: String,
    pub content: String,
    pub reasoning: String,
    pub run_id: Uuid,
    pub status: RunStatus,
    pub created_at: String,
    pub sources: Vec<ConversationSource>,
    pub usage: Option<serde_json::Value>,
    pub finish_reason: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationSource {
    pub note_id: i64,
    pub chunk_index: i32,
    pub citation: String,
    pub content: String,
    pub distance: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GenerationParameters {
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u64>,
    pub top_k: Option<usize>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRunInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<Uuid>,
    pub run_id: Uuid,
    pub text: String,
    pub expected_version: i64,
    #[serde(default)]
    pub parameters: GenerationParameters,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredRun {
    #[serde(default)]
    pub selection: Option<ModelSelection>,
    pub model: String,
    pub protocol: String,
    pub id: Uuid,
    pub conversation_id: Uuid,
    pub status: RunStatus,
    pub user_message_id: Uuid,
    pub assistant_message_id: Uuid,
    pub claimed: bool,
    pub cancel_requested: bool,
    pub created_at: String,
    pub error: Option<String>,
}
#[derive(Clone, Debug)]
pub struct RunLease {
    pub run_id: Uuid,
    pub token: Uuid,
}
#[derive(Clone, Debug)]
pub struct RunOutcome {
    pub status: RunStatus,
    pub error: Option<String>,
    pub usage: Option<serde_json::Value>,
    pub finish_reason: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationPage {
    pub items: Vec<Conversation>,
    pub next_cursor: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessagePage {
    pub items: Vec<StoredMessage>,
    pub next_cursor: Option<String>,
}
#[derive(Clone, Debug)]
pub struct HistoryTurn {
    pub question: String,
    pub answer: String,
    pub complete: bool,
}
pub struct PreparedConversationRequest {
    pub request: super::ai::AiRequest,
    pub context_trimmed: bool,
}
