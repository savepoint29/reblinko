use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TransferNote {
    pub content: String,
    #[serde(rename = "type")]
    pub note_type: i32,
    #[serde(default)]
    pub is_archived: bool,
    #[serde(default)]
    pub is_recycle: bool,
    #[serde(default)]
    pub is_top: bool,
    #[serde(default)]
    pub is_reviewed: bool,
    #[serde(default)]
    pub metadata: Option<Value>,
    #[serde(default)]
    pub sort_order: i32,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NotesTransfer {
    pub format: String,
    pub notes: Vec<TransferNote>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OperationResponse {
    pub id: String,
    pub kind: String,
    pub state: String,
    pub processed: i32,
    pub total: i32,
    pub artifact: Option<Value>,
    pub error_code: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OperationsResponse {
    pub operations: Vec<OperationResponse>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MaintenanceResponse {
    pub active: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableTransferNote {
    #[serde(flatten)]
    pub note: TransferNote,
    pub source_id: String,
    #[serde(default)]
    pub source_namespace: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NotesTransferV2 {
    pub format: String,
    pub version: u32,
    pub source_namespace: String,
    pub notes: Vec<PortableTransferNote>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ImportPreviewResponse {
    pub preview_id: String,
    pub new_count: i32,
    pub duplicate_count: i32,
    pub conflict_count: i32,
    pub warnings: Vec<String>,
    pub expires_in_seconds: i32,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TransferExportRequest {
    pub format: String,
    #[serde(default)]
    pub note_ids: Option<Vec<i64>>,
}

#[cfg(test)]
mod portable_tests {
    use super::*;
    #[test]
    fn v2_contract_deserializes_the_flat_portable_note_shape() {
        let raw = r#"{"format":"blinko-notes-v2","version":2,"source_namespace":"instance","notes":[{"source_id":"one","content":"note","type":1,"created_at":"2020-01-01T00:00:00.123000Z","updated_at":"2020-01-01T00:00:00.123000Z"}]}"#;
        let transfer: NotesTransferV2 = serde_json::from_str(raw).unwrap();
        assert_eq!(transfer.notes[0].source_id, "one");
        assert_eq!(transfer.notes[0].note.content, "note");
        assert_eq!(
            serde_json::to_value(transfer).unwrap()["notes"][0]["content"],
            "note"
        );
    }
}
