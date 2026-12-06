use crate::knowledge::{CommentAuthor, ReferenceResponse, TagResponse};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Deserialize)]
pub struct PublicShareAccessRequest {
    pub share_key: String,
    pub password: Option<String>,
    pub ticket: Option<String>,
}
#[derive(Clone, Debug, Default, Deserialize)]
pub struct PublicShareListRequest {
    pub page: Option<u32>,
    pub size: Option<u32>,
    pub search_text: Option<String>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct PublicGuestCommentRequest {
    pub share_key: String,
    pub password: Option<String>,
    pub ticket: Option<String>,
    pub content: String,
    pub guest_name: String,
    pub parent_id: Option<i64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicShareAttachment {
    #[serde(default)]
    pub alias_paths: Vec<String>,
    pub id: i64,
    pub name: String,
    pub path: String,
    pub size: String,
    pub attachment_type: String,
    pub sort_order: i32,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicShareCard {
    pub id: i64,
    pub content: String,
    pub note_type: i32,
    pub is_top: bool,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
    pub share_key: String,
    pub account: Option<CommentAuthor>,
    pub tags: Vec<TagResponse>,
    pub attachments: Vec<PublicShareAttachment>,
    pub references: Vec<ReferenceResponse>,
    pub referenced_by: Vec<ReferenceResponse>,
    pub comment_count: i64,
    pub history_count: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicShareProductDetail {
    pub has_password: bool,
    pub ticket: Option<String>,
    pub data: Option<PublicShareCard>,
    pub error: Option<String>,
}
