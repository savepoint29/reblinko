//! Provider-neutral Agent rounds. Wire aliases are distinct from display names.
use super::ai::AiUsage;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    Read,
    AskUser,
    ConfirmLocalWrite,
    ConfirmRemote,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolSource {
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentToolDefinition {
    pub alias: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub effect: ToolEffect,
    pub source: ToolSource,
}
#[derive(Clone, Debug, PartialEq)]
pub enum AgentMessage {
    System(String),
    User(String),
    Assistant {
        content: String,
        reasoning: String,
        calls: Vec<AgentToolCall>,
    },
    ToolResult {
        call_id: String,
        content: String,
        is_error: bool,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRequest {
    pub model: String,
    pub messages: Vec<AgentMessage>,
    pub tools: Vec<AgentToolDefinition>,
    pub temperature: Option<f64>,
    pub max_output_tokens: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentFinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFiltered,
    Other,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRound {
    pub content: String,
    pub reasoning: String,
    pub calls: Vec<AgentToolCall>,
    pub finish_reason: AgentFinishReason,
    pub usage: AiUsage,
}
#[derive(Clone, Debug, PartialEq)]
pub enum AgentAction {
    Finish(AgentRound),
    Execute(AgentRound),
}
#[derive(Clone, Debug, PartialEq)]
pub enum AgentProviderEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
    Usage(AiUsage),
    RoundEnd(AgentFinishReason),
}
