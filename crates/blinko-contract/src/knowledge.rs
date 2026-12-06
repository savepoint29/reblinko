use crate::api::{AttachmentResponse, NoteResponse};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReferenceResponse {
    pub note_id: i64,
    pub content: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteDetailResponse {
    pub note: NoteResponse,
    pub attachments: Vec<AttachmentResponse>,
    pub references: Vec<ReferenceResponse>,
    pub referenced_by: Vec<ReferenceResponse>,
    pub comment_count: i64,
    pub history_count: i64,
    pub tags: Vec<TagResponse>,
    pub can_edit: bool,
    pub is_internal_shared: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteCardsResponse {
    pub items: Vec<NoteDetailResponse>,
    pub page: u32,
    pub size: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TagResponse {
    pub id: i64,
    pub name: String,
    pub icon: String,
    pub parent: i64,
    pub sort_order: i32,
}
#[derive(Clone, Debug, Deserialize)]
pub struct TagIconRequest {
    pub icon: String,
}
#[derive(Clone, Debug, Deserialize)]
pub struct TagOrderRequest {
    pub sort_order: i32,
}
#[derive(Clone, Debug, Deserialize)]
pub struct TagRenameRequest {
    pub old_name: String,
    pub new_name: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommentAuthor {
    pub id: i64,
    pub name: String,
    pub nickname: String,
    pub image: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommentResponse {
    pub id: i64,
    pub content: String,
    pub replies: Vec<CommentResponse>,
    pub account: Option<CommentAuthor>,
    pub account_id: Option<i64>,
    pub note_id: i64,
    pub parent_id: Option<i64>,
    pub guest_name: Option<String>,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommentsResponse {
    pub total: i64,
    pub items: Vec<CommentResponse>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct CreateCommentRequest {
    pub content: String,
    pub parent_id: Option<i64>,
}
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CommentsQuery {
    pub page: Option<u32>,
    pub size: Option<u32>,
    pub ascending: Option<bool>,
}
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ResourceBrowserQuery {
    pub page: Option<u32>,
    pub size: Option<u32>,
    pub search_text: Option<String>,
    pub folder: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceBrowserResponse {
    pub created_at_millis: Option<i64>,
    pub updated_at_millis: Option<i64>,
    pub id: Option<i64>,
    pub path: String,
    pub name: String,
    pub size: Option<String>,
    pub attachment_type: Option<String>,
    pub note_id: Option<i64>,
    pub is_folder: bool,
    pub folder_name: Option<String>,
}
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ShareRequest {
    #[serde(default)]
    pub is_cancel: bool,
    pub password: Option<String>,
    pub expire_at: Option<String>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct PublicShareRequest {
    pub share_key: String,
    pub password: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicAttachmentResponse {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub attachment_type: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicNoteResponse {
    pub id: i64,
    pub content: String,
    pub attachments: Vec<PublicAttachmentResponse>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicDetailResponse {
    pub has_password: bool,
    pub data: Option<PublicNoteResponse>,
    pub error: Option<String>,
}
