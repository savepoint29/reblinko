//! Native conversation request DTOs. Domain/storage entities remain in core.
use serde::{Deserialize, Serialize};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateConversationRequest {
    pub title: String,
    pub mode: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameConversationRequest {
    pub title: String,
    pub expected_version: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteConversationRequest {
    pub expected_version: i64,
}
#[derive(Deserialize)]
pub struct ConversationPageQuery {
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}
#[derive(Serialize)]
pub struct RunStartEvent {
    pub request_id: String,
    pub run_id: String,
    pub conversation_id: String,
    pub message_id: String,
}
#[derive(Serialize)]
pub struct RunDoneEvent {
    pub status: String,
    pub finish_reason: Option<String>,
}
