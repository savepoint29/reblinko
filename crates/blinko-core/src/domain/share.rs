use serde_json::Value;

use super::{note::Note, reference::NoteReferenceRelations, tag::Tag};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShareNoteRequest {
    pub is_cancel: bool,
    pub password: Option<String>,
    pub expire_at: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicShareListQuery {
    pub page: u32,
    pub size: u32,
    pub search_text: String,
}

impl Default for PublicShareListQuery {
    fn default() -> Self {
        Self {
            page: 1,
            size: 30,
            search_text: String::new(),
        }
    }
}

impl PublicShareListQuery {
    #[must_use]
    pub fn normalized_page(&self) -> u32 {
        self.page.max(1)
    }

    #[must_use]
    pub fn normalized_size(&self) -> u32 {
        self.size.clamp(1, 500)
    }

    #[must_use]
    pub fn offset(&self) -> i64 {
        i64::from(self.normalized_page().saturating_sub(1)) * i64::from(self.normalized_size())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareOwner {
    pub id: i64,
    pub name: String,
    pub nickname: String,
    pub image: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShareAttachment {
    /// Exact historical catalog paths from completed relocation intents.
    pub alias_paths: Vec<String>,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareTagRelation {
    pub id: i64,
    pub note_id: i64,
    pub tag_id: i64,
    pub tag: Tag,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicSharedNote {
    pub note: Note,
    pub owner: Option<ShareOwner>,
    pub attachments: Vec<ShareAttachment>,
    pub tags: Vec<ShareTagRelation>,
    pub references: NoteReferenceRelations,
    pub comment_count: i64,
    pub history_count: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicShareDetailError {
    Expired,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicShareDetail {
    pub has_password: bool,
    pub data: Option<PublicSharedNote>,
    pub error: Option<PublicShareDetailError>,
}
