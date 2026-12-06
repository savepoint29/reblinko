use blinko_core::{
    AppError,
    domain::note::{NewNote, NoteListQuery, NoteOrderDirection, NotePatch, NoteTimeOrder},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum LegacyApiError {
    #[error("unsupported legacy note option in current phase: {0}")]
    Unsupported(&'static str),

    #[error("invalid legacy note option: {0}")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyFacadeError {
    pub status: u16,
    pub error: String,
}

#[must_use]
pub fn legacy_note_detail_not_found() -> Option<serde_json::Value> {
    None
}

#[must_use]
pub fn legacy_note_upsert_error(error: &AppError) -> LegacyFacadeError {
    match error {
        AppError::NotFound(_) | AppError::Forbidden(_) => LegacyFacadeError {
            status: 500,
            error: "Note not found or you do not have edit permission".to_owned(),
        },
        AppError::Unauthorized(_) => LegacyFacadeError {
            status: 401,
            error: "Unauthorized".to_owned(),
        },
        _ => LegacyFacadeError {
            status: 500,
            error: "Internal server error".to_owned(),
        },
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LegacyNoteListInput {
    pub tag_id: Option<i64>,
    pub page: u32,
    pub size: u32,
    pub order_by: String,
    #[serde(rename = "type")]
    pub note_type: i32,
    pub is_archived: Option<bool>,
    pub is_share: Option<bool>,
    pub is_recycle: bool,
    pub search_text: String,
    pub without_tag: bool,
    pub with_file: bool,
    pub with_link: bool,
    pub is_use_ai_query: bool,
    pub start_date: Option<Value>,
    pub end_date: Option<Value>,
    pub has_todo: bool,
}

impl Default for LegacyNoteListInput {
    fn default() -> Self {
        Self {
            tag_id: None,
            page: 1,
            size: 30,
            order_by: "desc".to_owned(),
            note_type: -1,
            is_archived: Some(false),
            is_share: None,
            is_recycle: false,
            search_text: String::new(),
            without_tag: false,
            with_file: false,
            with_link: false,
            is_use_ai_query: false,
            start_date: None,
            end_date: None,
            has_todo: false,
        }
    }
}

impl LegacyNoteListInput {
    pub fn into_core(self, time_order: NoteTimeOrder) -> Result<NoteListQuery, LegacyApiError> {
        validate_note_type(self.note_type)?;
        let direction = match self.order_by.as_str() {
            "asc" => NoteOrderDirection::Asc,
            "desc" => NoteOrderDirection::Desc,
            _ => return Err(LegacyApiError::Invalid("orderBy")),
        };
        if self.is_use_ai_query && !self.search_text.trim().is_empty() {
            return Err(LegacyApiError::Unsupported("isUseAiQuery"));
        }

        let search_text = (!self.search_text.is_empty()).then_some(self.search_text);
        let start_date = legacy_date_string(self.start_date, "startDate")?;
        let end_date = legacy_date_string(self.end_date, "endDate")?;
        let (start_date, end_date) = if start_date.is_some() && end_date.is_some() {
            (start_date, end_date)
        } else {
            (None, None)
        };

        Ok(NoteListQuery {
            page: self.page,
            size: self.size,
            note_type: (self.note_type != -1).then_some(self.note_type),
            is_archived: self.is_archived,
            // Upstream ignores isShare whenever searchText is non-empty.
            is_share: search_text.is_none().then_some(self.is_share).flatten(),
            is_recycle: self.is_recycle,
            tag_id: self.tag_id.filter(|tag_id| *tag_id != 0),
            search_text,
            without_tag: self.without_tag,
            with_file: self.with_file,
            with_link: self.with_link,
            start_date,
            end_date,
            has_todo: self.has_todo,
            direction,
            time_order,
        })
    }
}

fn legacy_date_string(
    value: Option<Value>,
    field: &'static str,
) -> Result<Option<String>, LegacyApiError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(LegacyApiError::Invalid(field)),
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyNoteDetailInput {
    pub id: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyAttachmentInput {
    pub name: String,
    pub path: String,
    pub size: Value,
    #[serde(rename = "type")]
    pub attachment_type: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LegacyNoteUpsertInput {
    pub content: Option<String>,
    #[serde(rename = "type")]
    pub note_type: i32,
    pub attachments: Vec<LegacyAttachmentInput>,
    pub id: Option<i64>,
    pub is_archived: Option<bool>,
    pub is_top: Option<bool>,
    pub is_share: Option<bool>,
    pub is_recycle: Option<bool>,
    pub references: Option<Vec<i64>>,
    pub created_at: Option<Value>,
    pub updated_at: Option<Value>,
    pub metadata: Option<Value>,
}

impl Default for LegacyNoteUpsertInput {
    fn default() -> Self {
        Self {
            content: None,
            note_type: -1,
            attachments: Vec::new(),
            id: None,
            is_archived: None,
            is_top: None,
            is_share: None,
            is_recycle: None,
            references: None,
            created_at: None,
            updated_at: None,
            metadata: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LegacyNoteUpsert {
    Create {
        note: NewNote,
        references: Option<Vec<i64>>,
        attachment_paths: Vec<String>,
    },
    Update {
        note_id: i64,
        patch: NotePatch,
        references: Option<Vec<i64>>,
        attachment_paths: Vec<String>,
    },
}

impl LegacyNoteUpsertInput {
    pub fn into_core(self) -> Result<LegacyNoteUpsert, LegacyApiError> {
        validate_note_type(self.note_type)?;

        let attachment_paths = self
            .attachments
            .iter()
            .map(|attachment| attachment.path.clone())
            .collect();

        if self.created_at.is_some() {
            return Err(LegacyApiError::Unsupported("createdAt"));
        }
        if self.updated_at.is_some() {
            return Err(LegacyApiError::Unsupported("updatedAt"));
        }

        if let Some(note_id) = self.id {
            return Ok(LegacyNoteUpsert::Update {
                note_id,
                patch: NotePatch {
                    content: self.content,
                    note_type: (self.note_type != -1).then_some(self.note_type),
                    is_archived: self.is_archived,
                    is_recycle: self.is_recycle,
                    is_share: self.is_share,
                    is_top: self.is_top,
                    metadata: self.metadata,
                    ..NotePatch::default()
                },
                references: self.references,
                attachment_paths,
            });
        }

        Ok(LegacyNoteUpsert::Create {
            note: NewNote {
                content: self.content.unwrap_or_default(),
                note_type: self.note_type,
                is_share: self.is_share.unwrap_or(false),
                is_top: self.is_top.unwrap_or(false),
                metadata: self.metadata,
                sort_order: 0,
                ..NewNote::default()
            },
            references: self.references,
            attachment_paths,
        })
    }
}

fn validate_note_type(note_type: i32) -> Result<(), LegacyApiError> {
    if matches!(note_type, -1..=2) {
        Ok(())
    } else {
        Err(LegacyApiError::Invalid("type"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_list_minus_one_maps_to_no_type_filter() {
        let query = LegacyNoteListInput::default()
            .into_core(NoteTimeOrder::UpdatedAt)
            .expect("legacy list");

        assert_eq!(query.note_type, None);
        assert_eq!(query.is_archived, Some(false));
        assert_eq!(query.direction, NoteOrderDirection::Desc);
    }

    #[test]
    fn legacy_search_filters_map_into_core_query() {
        let query = LegacyNoteListInput {
            tag_id: Some(7),
            search_text: "星空".to_owned(),
            is_share: Some(true),
            without_tag: true,
            with_file: true,
            with_link: true,
            start_date: Some(Value::String("2026-01-01T00:00:00.000Z".to_owned())),
            end_date: Some(Value::String("2026-12-31T23:59:59.999Z".to_owned())),
            has_todo: true,
            ..LegacyNoteListInput::default()
        }
        .into_core(NoteTimeOrder::UpdatedAt)
        .expect("legacy search query");

        assert_eq!(query.tag_id, Some(7));
        assert_eq!(query.search_text.as_deref(), Some("星空"));
        assert_eq!(query.is_share, None);
        assert!(query.without_tag);
        assert!(query.with_file);
        assert!(query.with_link);
        assert!(query.has_todo);
        assert_eq!(
            query.start_date.as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(query.end_date.as_deref(), Some("2026-12-31T23:59:59.999Z"));
    }

    #[test]
    fn non_empty_ai_search_stays_deferred() {
        let error = LegacyNoteListInput {
            search_text: "@summarize".to_owned(),
            is_use_ai_query: true,
            ..LegacyNoteListInput::default()
        }
        .into_core(NoteTimeOrder::UpdatedAt)
        .expect_err("AI query belongs to the later AI phase");

        assert_eq!(error, LegacyApiError::Unsupported("isUseAiQuery"));
    }

    #[test]
    fn legacy_create_preserves_minus_one_type() {
        let mapped = LegacyNoteUpsertInput::default()
            .into_core()
            .expect("legacy upsert");

        let LegacyNoteUpsert::Create { note, .. } = mapped else {
            panic!("expected create");
        };
        assert_eq!(note.note_type, -1);
        assert_eq!(note.content, "");
    }

    #[test]
    fn legacy_update_minus_one_omits_type_patch() {
        let mapped = LegacyNoteUpsertInput {
            id: Some(42),
            content: Some("changed".to_owned()),
            ..LegacyNoteUpsertInput::default()
        }
        .into_core()
        .expect("legacy update");

        let LegacyNoteUpsert::Update { note_id, patch, .. } = mapped else {
            panic!("expected update");
        };
        assert_eq!(note_id, 42);
        assert_eq!(patch.note_type, None);
        assert_eq!(patch.content.as_deref(), Some("changed"));
    }

    #[test]
    fn attachment_inputs_map_to_paths() {
        let mapped = LegacyNoteUpsertInput {
            attachments: vec![LegacyAttachmentInput {
                name: "a.png".to_owned(),
                path: "/api/file/a.png".to_owned(),
                size: Value::from(1),
                attachment_type: "image/png".to_owned(),
            }],
            ..LegacyNoteUpsertInput::default()
        }
        .into_core()
        .expect("attachments are supported in P4.2");

        let LegacyNoteUpsert::Create {
            attachment_paths, ..
        } = mapped
        else {
            panic!("expected create");
        };
        assert_eq!(attachment_paths, vec!["/api/file/a.png"]);
    }

    #[test]
    fn timestamp_upsert_inputs_remain_deferred() {
        let error = LegacyNoteUpsertInput {
            created_at: Some(Value::String("2026-01-01T00:00:00Z".to_owned())),
            ..LegacyNoteUpsertInput::default()
        }
        .into_core()
        .expect_err("createdAt remains deferred");

        assert_eq!(error, LegacyApiError::Unsupported("createdAt"));
    }

    #[test]
    fn update_not_found_maps_to_legacy_edit_error() {
        assert_eq!(
            legacy_note_upsert_error(&AppError::NotFound("note not found".to_owned())),
            LegacyFacadeError {
                status: 500,
                error: "Note not found or you do not have edit permission".to_owned(),
            }
        );
    }
}
