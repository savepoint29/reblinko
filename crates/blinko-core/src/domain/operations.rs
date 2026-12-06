use serde_json::Value;
use uuid::Uuid;
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TransferNote {
    pub content: String,
    pub note_type: i32,
    pub is_archived: bool,
    pub is_recycle: bool,
    pub is_top: bool,
    pub is_reviewed: bool,
    pub metadata: Option<Value>,
    pub sort_order: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Operation {
    pub id: Uuid,
    pub kind: String,
    pub state: String,
    pub processed: i32,
    pub total: i32,
    pub artifact: Option<Value>,
    pub error_code: Option<String>,
}

/// A normalized portable source; timestamps are validated UTC RFC3339 strings.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PortableNote {
    pub source_namespace: String,
    pub source_id: String,
    pub source_digest: String,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub note: TransferNote,
}
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PortableBatch {
    pub notes: Vec<PortableNote>,
    pub warnings: Vec<String>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SourceDisposition {
    New,
    Duplicate,
    Conflict,
}
/// A tombstone and user edits never authorize an overwrite or resurrection.
pub fn source_disposition(
    existing_digest: Option<&str>,
    incoming_digest: &str,
) -> SourceDisposition {
    match existing_digest {
        None => SourceDisposition::New,
        Some(digest) if digest == incoming_digest => SourceDisposition::Duplicate,
        Some(_) => SourceDisposition::Conflict,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportPreview {
    pub preview_id: String,
    pub new_count: i32,
    pub duplicate_count: i32,
    pub conflict_count: i32,
    pub warnings: Vec<String>,
    pub expires_in_seconds: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ExportSelection {
    pub format: String,
    pub note_ids: Option<Vec<i64>>,
}
pub const MAX_NOTE_CONTENT_BYTES: usize = 1024 * 1024;

/// Domain limits and identities apply equally to JSON and archive adapters.
pub fn validate_portable_batch(batch: &PortableBatch) -> crate::AppResult<()> {
    use crate::AppError;
    let invalid = || AppError::InvalidInput("invalid portable batch or source identity".into());
    if batch.notes.is_empty() || batch.notes.len() > 1000 {
        return Err(invalid());
    }
    let mut identities = std::collections::HashSet::new();
    let mut bytes = 0usize;
    for n in &batch.notes {
        bytes += n.note.content.len() + n.note.metadata.as_ref().map_or(0, |m| m.to_string().len());
        if n.source_namespace.is_empty()
            || n.source_namespace.len() > 256
            || n.source_id.is_empty()
            || n.source_id.len() > 256
            || n.note.content.len() > MAX_NOTE_CONTENT_BYTES
            || ![-1, 0, 1, 2].contains(&n.note.note_type)
            || !identities.insert((&n.source_namespace, &n.source_id))
        {
            return Err(invalid());
        }
    }
    if bytes > 256 * 1024 * 1024 {
        return Err(invalid());
    }
    Ok(())
}
