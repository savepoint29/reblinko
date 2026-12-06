use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HealthResponse {
    pub status: String,
    pub service: String,
}

impl HealthResponse {
    #[must_use]
    pub fn ok(service: impl Into<String>) -> Self {
        Self {
            status: "ok".to_owned(),
            service: service.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReadinessResponse {
    pub status: String,
    pub database: String,
    pub platform: String,
}

impl ReadinessResponse {
    #[must_use]
    pub fn ready(platform: impl Into<String>) -> Self {
        Self {
            status: "ready".to_owned(),
            database: "ready".to_owned(),
            platform: platform.into(),
        }
    }

    #[must_use]
    pub fn database_unavailable(platform: impl Into<String>) -> Self {
        Self {
            status: "not_ready".to_owned(),
            database: "unavailable".to_owned(),
            platform: platform.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LoginRequest {
    pub name: String,
    pub password: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AuthUser {
    pub id: i64,
    pub name: String,
    pub role: String,
    pub nickname: String,
    pub image: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LoginResponse {
    pub user: AuthUser,
    pub token: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_two_factor: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_millis: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VerifyTwoFactorRequest {
    pub challenge: String,
    pub code: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TwoFactorStatusResponse {
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TwoFactorSetupResponse {
    pub secret: String,
    pub otpauth_url: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EnableTwoFactorRequest {
    pub secret: String,
    pub code: String,
    #[serde(default)]
    pub current_password: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DisableTwoFactorRequest {
    pub code: String,
    #[serde(default)]
    pub current_password: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TwoFactorMutationResponse {
    pub enabled: bool,
    pub token: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProfileResponse {
    pub user: AuthUser,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct NoteResponse {
    pub id: i64,
    pub note_type: i32,
    pub content: String,
    pub is_archived: bool,
    pub is_recycle: bool,
    pub is_share: bool,
    pub is_top: bool,
    pub is_reviewed: bool,
    pub share_password: String,
    pub share_encrypted_url: Option<String>,
    pub share_expiry_millis: Option<i64>,
    pub share_max_view: Option<i32>,
    pub share_view_count: Option<i32>,
    pub metadata: Option<Value>,
    pub account_id: Option<i64>,
    pub sort_order: i32,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct NoteListResponse {
    pub items: Vec<NoteResponse>,
    pub page: u32,
    pub size: u32,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct CreateNoteRequest {
    pub created_at_millis: Option<i64>,
    pub updated_at_millis: Option<i64>,
    pub content: String,
    pub note_type: i32,
    pub is_share: bool,
    pub is_top: bool,
    pub metadata: Option<Value>,
    pub sort_order: i32,
    pub references: Option<Vec<i64>>,
    pub attachment_paths: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct UpdateNoteRequest {
    pub created_at_millis: Option<i64>,
    pub updated_at_millis: Option<i64>,
    pub content: Option<String>,
    pub note_type: Option<i32>,
    pub is_archived: Option<bool>,
    pub is_recycle: Option<bool>,
    pub is_share: Option<bool>,
    pub is_top: Option<bool>,
    pub is_reviewed: Option<bool>,
    pub metadata: Option<Value>,
    pub sort_order: Option<i32>,
    pub references: Option<Vec<i64>>,
    pub attachment_paths: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct NoteListRequest {
    pub page: Option<u32>,
    pub size: Option<u32>,
    pub note_type: Option<i32>,
    pub is_archived: Option<bool>,
    pub is_recycle: Option<bool>,
    pub direction: Option<String>,
    pub time_order: Option<String>,
    pub search_text: Option<String>,
    pub tag_id: Option<i64>,
    pub without_tag: Option<bool>,
    pub with_file: Option<bool>,
    pub with_link: Option<bool>,
    pub has_todo: Option<bool>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub is_share: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ErrorResponse {
    pub error: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AttachmentResponse {
    pub id: i64,
    pub is_share: bool,
    pub share_password: String,
    pub name: String,
    pub path: String,
    pub size: String,
    pub attachment_type: String,
    pub note_id: Option<i64>,
    pub account_id: Option<i64>,
    pub sort_order: i32,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
    pub prefix_path: Option<String>,
    pub depth: Option<i32>,
    pub metadata: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WebhookConfigResponse {
    pub endpoint: Option<String>,
    pub enabled: bool,
    pub has_secret: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct UpdateWebhookConfigRequest {
    pub endpoint: Option<String>,
    pub secret: Option<String>,
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetupStatusResponse {
    pub needs_setup: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetupInitializeRequest {
    pub name: String,
    pub password: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PluginDocumentSummaryResponse {
    pub plugin_id: String,
    pub doc_key: String,
    pub updated_at_millis: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PluginDocumentListResponse {
    pub items: Vec<PluginDocumentSummaryResponse>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PluginDocumentResponse {
    pub plugin_id: String,
    pub doc_key: String,
    pub content: Value,
    pub updated_at_millis: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct UpsertPluginDocumentRequest {
    pub content: Value,
}
