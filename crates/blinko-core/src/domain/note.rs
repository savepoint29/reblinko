use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewNote {
    pub created_at_millis: Option<i64>,
    pub updated_at_millis: Option<i64>,
    pub content: String,
    pub note_type: i32,
    pub is_share: bool,
    pub is_top: bool,
    pub metadata: Option<Value>,
    pub sort_order: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotePatch {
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
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoteOrderDirection {
    Asc,
    Desc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoteTimeOrder {
    CreatedAt,
    UpdatedAt,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteListQuery {
    pub page: u32,
    pub size: u32,
    pub note_type: Option<i32>,
    pub is_archived: Option<bool>,
    pub is_share: Option<bool>,
    pub is_recycle: bool,
    pub tag_id: Option<i64>,
    pub search_text: Option<String>,
    pub without_tag: bool,
    pub with_file: bool,
    pub with_link: bool,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub has_todo: bool,
    pub direction: NoteOrderDirection,
    pub time_order: NoteTimeOrder,
}

impl Default for NoteListQuery {
    fn default() -> Self {
        Self {
            page: 1,
            size: 30,
            note_type: None,
            is_archived: Some(false),
            is_share: None,
            is_recycle: false,
            tag_id: None,
            search_text: None,
            without_tag: false,
            with_file: false,
            with_link: false,
            start_date: None,
            end_date: None,
            has_todo: false,
            direction: NoteOrderDirection::Desc,
            time_order: NoteTimeOrder::UpdatedAt,
        }
    }
}

impl NoteListQuery {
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

/// Changes applied atomically with a note save. Attachment paths retain the
/// legacy additive linking contract; omitted references preserve existing links.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NoteRelations {
    pub references: Option<Vec<i64>>,
    pub attachment_paths: Vec<String>,
}

/// Explicit dates use UTC epoch milliseconds, restricted to ISO calendar years
/// 0001..9999 so JavaScript, PostgreSQL and native DTOs round-trip consistently.
pub fn validate_note_dates(created: Option<i64>, updated: Option<i64>) -> crate::AppResult<()> {
    for value in [created, updated].into_iter().flatten() {
        if !(-62_135_596_800_000..=253_402_300_799_999).contains(&value) {
            return Err(crate::AppError::InvalidInput(
                "note date outside UTC years 0001..9999".into(),
            ));
        }
    }
    Ok(())
}
