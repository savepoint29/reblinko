//! Durable Agent identities and confirmation records; no credentials.
use super::{
    agent::{AgentToolCall, AgentToolDefinition, ToolEffect, ToolSource},
    conversations::{GenerationParameters, StoredRun},
};
use crate::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct AgentToolSelection {
    pub builtin: Vec<String>,
    pub remote: Vec<AgentRemoteToolRef>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct AgentRemoteToolRef {
    pub server_id: i64,
    pub name: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "zero_revision")]
    pub revision: i64,
}
fn zero_revision(value: &i64) -> bool {
    *value == 0
}
pub fn normalize_tool_selection(
    mut selection: AgentToolSelection,
) -> AppResult<AgentToolSelection> {
    let invalid = || AppError::InvalidInput("Invalid Agent tool selection".into());
    if selection.builtin.len() > 7
        || selection.remote.len() > 12
        || selection.builtin.len() + selection.remote.len() > 16
        || selection.builtin.len() + selection.remote.len() == 0
    {
        return Err(invalid());
    }
    let allowed = [
        "notes.search",
        "notes.get",
        "notes.create",
        "notes.update_content",
        "notes.summarize_range",
        "notes.stats",
        "interaction.ask_user",
    ];
    if selection
        .builtin
        .iter()
        .any(|s| !allowed.contains(&s.as_str()))
        || selection.remote.iter().any(|s| {
            s.server_id <= 0
                || s.revision < 0
                || s.name.is_empty()
                || s.name.len() > 128
                || s.fingerprint.is_empty()
                || s.fingerprint.len() > 128
        })
    {
        return Err(invalid());
    }
    selection.builtin.sort();
    selection.remote.sort();
    if selection.builtin.windows(2).any(|x| x[0] == x[1])
        || selection
            .remote
            .windows(2)
            .any(|x| x[0].server_id == x[1].server_id && x[0].name == x[1].name)
        || selection
            .remote
            .iter()
            .map(|r| r.server_id)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            > 2
    {
        return Err(invalid());
    }
    Ok(selection)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgentRunInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities_version: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub run_id: Uuid,
    pub text: String,
    pub expected_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<Uuid>,
    #[serde(default)]
    pub parameters: GenerationParameters,
    pub tools: AgentToolSelection,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentStepState {
    Proposed,
    AwaitingApproval,
    AwaitingAnswer,
    Answered,
    Approved,
    Executing,
    Succeeded,
    Failed,
    Denied,
    OutcomeUnknown,
    Cancelled,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentDecision {
    Approve,
    Deny,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentPhase {
    Preparing,
    Model,
    AwaitingApproval,
    AwaitingAnswer,
    Tool,
    Finished,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentNoteTarget {
    pub note_id: i64,
    pub content: String,
    pub content_hash: String,
    pub updated_at_millis: i64,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeCertainty {
    Known,
    Unknown,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentToolOutcome {
    pub content: String,
    pub is_error: bool,
    pub certainty: OutcomeCertainty,
    pub source_note_ids: Vec<i64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentStep {
    pub id: Uuid,
    pub run_id: Uuid,
    pub sequence: i64,
    pub round: u8,
    pub call_id: String,
    pub alias: String,
    pub name: String,
    pub source: ToolSource,
    pub effect: ToolEffect,
    pub arguments: serde_json::Value,
    pub target_snapshot: Option<AgentNoteTarget>,
    pub version: i64,
    pub state: AgentStepState,
    pub result: Option<AgentToolOutcome>,
    pub error: Option<String>,
    pub approval_expires_at: String,
}
#[derive(Clone, Debug)]
pub struct PreparedAgentCall {
    pub call: AgentToolCall,
    pub definition: AgentToolDefinition,
    pub target_snapshot: Option<AgentNoteTarget>,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AgentCounters {
    pub model_rounds: u8,
    pub tool_calls: u8,
    pub text_bytes: u64,
    pub reasoning_bytes: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRunDetails {
    pub capabilities_version: u8,
    pub timezone: Option<String>,
    pub server_time: String,
    pub source_status: String,
    pub run: StoredRun,
    pub phase: AgentPhase,
    pub tools: Vec<AgentToolDefinition>,
    pub counters: AgentCounters,
    pub deadline_at: String,
}
