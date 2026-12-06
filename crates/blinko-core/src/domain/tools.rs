//! Portable tool-calling contracts; no provider, MCP, database or runtime details.
use serde_json::Value;
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}
#[derive(Clone, Debug, PartialEq)]
pub enum ToolMessage {
    System(String),
    User(String),
    Assistant {
        content: String,
        calls: Vec<ToolCall>,
    },
    Result {
        call_id: String,
        content: String,
        is_error: bool,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolRequest {
    pub model: String,
    pub messages: Vec<ToolMessage>,
    pub tools: Vec<ToolDefinition>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolRound {
    pub content: String,
    pub calls: Vec<ToolCall>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutcome {
    pub content: String,
    pub is_error: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolStep {
    pub name: String,
    pub is_error: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolRun {
    pub answer: String,
    pub steps: Vec<ToolStep>,
}
