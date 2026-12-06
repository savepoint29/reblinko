use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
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

#[derive(Clone, Debug, PartialEq)]
pub struct NewAttachment {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub attachment_type: String,
    pub note_id: Option<i64>,
    pub prefix_path: String,
    pub depth: Option<i32>,
    pub metadata: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttachmentUpload {
    pub name: String,
    pub attachment_type: String,
    pub note_id: Option<i64>,
    pub expected_size: Option<u64>,
    pub metadata: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttachmentAccess {
    pub attachment: Attachment,
    pub note_account_id: Option<i64>,
    pub note_is_share: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttachmentBrowserQuery {
    pub page: u32,
    pub size: u32,
    pub search_text: String,
    pub folder: Option<String>,
}

impl Default for AttachmentBrowserQuery {
    fn default() -> Self {
        Self {
            page: 1,
            size: 10,
            search_text: String::new(),
            folder: None,
        }
    }
}

impl AttachmentBrowserQuery {
    #[must_use]
    pub fn offset(&self) -> usize {
        self.page
            .max(1)
            .saturating_sub(1)
            .saturating_mul(self.size.max(1)) as usize
    }

    #[must_use]
    pub fn limit(&self) -> usize {
        self.size.clamp(1, 500) as usize
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttachmentBrowserItem {
    pub id: Option<i64>,
    pub path: String,
    pub name: String,
    pub size: Option<String>,
    pub attachment_type: Option<String>,
    pub is_share: bool,
    pub share_password: String,
    pub note_id: Option<i64>,
    pub sort_order: i32,
    pub created_at_millis: Option<i64>,
    pub updated_at_millis: Option<i64>,
    pub is_folder: bool,
    pub folder_name: Option<String>,
}

impl From<Attachment> for AttachmentBrowserItem {
    fn from(attachment: Attachment) -> Self {
        Self {
            id: Some(attachment.id),
            path: attachment.path,
            name: attachment.name,
            size: Some(attachment.size),
            attachment_type: Some(attachment.attachment_type),
            is_share: attachment.is_share,
            share_password: attachment.share_password,
            note_id: attachment.note_id,
            sort_order: attachment.sort_order,
            created_at_millis: Some(attachment.created_at_millis),
            updated_at_millis: Some(attachment.updated_at_millis),
            is_folder: false,
            folder_name: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttachmentLocationUpdate {
    pub name: String,
    pub path: String,
    pub prefix_path: String,
    pub depth: Option<i32>,
}
