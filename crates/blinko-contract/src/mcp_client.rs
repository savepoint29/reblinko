use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerUpdate {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default = "enabled")]
    pub enabled: bool,
}
fn enabled() -> bool {
    true
}
#[derive(Serialize)]
pub struct McpServerResponse {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub has_token: bool,
    pub transport: String,
}
#[derive(Serialize)]
pub struct McpServersResponse {
    pub servers: Vec<McpServerResponse>,
    pub allowed_origins: Vec<String>,
    pub legacy_import_available: bool,
}
#[derive(Serialize)]
pub struct McpRemoteTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}
#[derive(Serialize)]
pub struct McpToolsResponse {
    pub tools: Vec<McpRemoteTool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpCallRequest {
    pub run_id: String,
    pub tool: String,
    pub arguments: Value,
    pub approved: bool,
}
#[derive(Serialize)]
pub struct McpCallResponse {
    pub result: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpRunRequest {
    pub run_id: String,
    pub prompt: String,
    pub approved_tools: Vec<String>,
}
#[derive(Serialize)]
pub struct McpRunStep {
    pub name: String,
    pub is_error: bool,
}
#[derive(Serialize)]
pub struct McpRunResponse {
    pub answer: String,
    pub steps: Vec<McpRunStep>,
}
#[derive(Serialize)]
pub struct McpAuditResponse {
    pub entries: Vec<Value>,
}
#[derive(Serialize)]
pub struct McpLegacySkip {
    pub name: String,
    pub reason: String,
}
#[derive(Serialize)]
pub struct McpLegacyImportResponse {
    pub imported: u32,
    pub skipped: Vec<McpLegacySkip>,
}
