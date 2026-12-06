//! Scoped plugin document domain types and strict validation rules (ADR 0035).

use serde_json::Value;

use crate::{AppError, AppResult};

/// Maximum serialized JSON payload size for a single plugin document (64 KiB).
pub const MAX_PLUGIN_DOC_BYTES: usize = 64 * 1024;
/// Maximum number of documents stored per `(account_id, plugin_id)`.
pub const MAX_DOCS_PER_PLUGIN: usize = 256;
pub const MAX_PLUGIN_ID_LEN: usize = 64;
pub const MAX_DOC_KEY_LEN: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub struct PluginDocument {
    pub plugin_id: String,
    pub doc_key: String,
    pub content: Value,
    pub updated_at_millis: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginDocumentSummary {
    pub plugin_id: String,
    pub doc_key: String,
    pub updated_at_millis: i64,
}

/// Validates a canonical `plugin_id`: 1..=64 chars, starts with `[a-z0-9]`,
/// remaining chars in `[a-z0-9._-]`, never containing `..`.
pub fn validate_plugin_id(plugin_id: &str) -> AppResult<&str> {
    if plugin_id.is_empty() || plugin_id.len() > MAX_PLUGIN_ID_LEN {
        return Err(AppError::InvalidInput(format!(
            "plugin_id must be 1..={MAX_PLUGIN_ID_LEN} ASCII characters"
        )));
    }
    let bytes = plugin_id.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(AppError::InvalidInput(
            "plugin_id must start with a lowercase letter or digit".into(),
        ));
    }
    if plugin_id.contains("..") {
        return Err(AppError::InvalidInput(
            "plugin_id must not contain '..'".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(AppError::InvalidInput(
            "plugin_id may only contain lowercase letters, digits, '.', '_', and '-'".into(),
        ));
    }
    Ok(plugin_id)
}

/// Validates a canonical `doc_key`: 1..=128 chars, starts with `[a-zA-Z0-9]`,
/// remaining chars in `[a-zA-Z0-9._:-]`, single URL segment (no `/`, no `..`).
pub fn validate_doc_key(doc_key: &str) -> AppResult<&str> {
    if doc_key.is_empty() || doc_key.len() > MAX_DOC_KEY_LEN {
        return Err(AppError::InvalidInput(format!(
            "doc_key must be 1..={MAX_DOC_KEY_LEN} ASCII characters"
        )));
    }
    let bytes = doc_key.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(AppError::InvalidInput(
            "doc_key must start with an ASCII letter or digit".into(),
        ));
    }
    if doc_key.contains("..") {
        return Err(AppError::InvalidInput(
            "doc_key must not contain '..'".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return Err(AppError::InvalidInput(
            "doc_key may only contain ASCII letters, digits, '.', '_', ':', and '-'".into(),
        ));
    }
    Ok(doc_key)
}

fn contains_nul_char(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('\0'),
        Value::Array(items) => items.iter().any(contains_nul_char),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| k.contains('\0') || contains_nul_char(v)),
        _ => false,
    }
}

/// Validates that a plugin document payload is a JSON object without NUL characters and serializes within `MAX_PLUGIN_DOC_BYTES`.
pub fn validate_document_content(content: &Value) -> AppResult<String> {
    if !content.is_object() {
        return Err(AppError::InvalidInput(
            "plugin document content must be a JSON object".into(),
        ));
    }
    if contains_nul_char(content) {
        return Err(AppError::InvalidInput(
            "plugin document must not contain NUL characters".into(),
        ));
    }
    let serialized = serde_json::to_string(content)
        .map_err(|e| AppError::InvalidInput(format!("invalid JSON document: {e}")))?;
    if serialized.len() > MAX_PLUGIN_DOC_BYTES {
        return Err(AppError::InvalidInput(format!(
            "plugin document exceeds maximum size of {MAX_PLUGIN_DOC_BYTES} bytes"
        )));
    }
    Ok(serialized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_plugin_ids_and_rejects_traversal_or_uppercase() {
        assert_eq!(
            validate_plugin_id("blinko.word-stats").unwrap(),
            "blinko.word-stats"
        );
        assert_eq!(validate_plugin_id("my_plugin-1").unwrap(), "my_plugin-1");
        assert!(validate_plugin_id("").is_err());
        assert!(validate_plugin_id("Blinko.Plugin").is_err());
        assert!(validate_plugin_id(".leading-dot").is_err());
        assert!(validate_plugin_id("a..b").is_err());
        assert!(validate_plugin_id("a/b").is_err());
        assert!(validate_plugin_id(&"a".repeat(MAX_PLUGIN_ID_LEN + 1)).is_err());
    }

    #[test]
    fn validates_doc_keys_and_enforces_size_limit() {
        assert_eq!(validate_doc_key("settings").unwrap(), "settings");
        assert_eq!(
            validate_doc_key("theme:nord-frost_v1").unwrap(),
            "theme:nord-frost_v1"
        );
        assert!(validate_doc_key("").is_err());
        assert!(validate_doc_key("../secret").is_err());
        assert!(validate_doc_key("nested/path").is_err());
        assert!(validate_doc_key("key..two").is_err());
        assert!(validate_doc_key(&"k".repeat(MAX_DOC_KEY_LEN + 1)).is_err());

        assert!(validate_document_content(&json!({"enabled": true})).is_ok());
        assert!(validate_document_content(&json!(null)).is_err());
        assert!(validate_document_content(&json!("raw-string")).is_err());
        assert!(validate_document_content(&json!([1, 2, 3])).is_err());
        assert!(validate_document_content(&json!({"text": "bad\u{0000}value"})).is_err());
        assert!(validate_document_content(&json!({"nested": [{"a\u{0000}b": 1}]})).is_err());
        let oversized = json!({ "blob": "x".repeat(MAX_PLUGIN_DOC_BYTES) });
        assert!(validate_document_content(&oversized).is_err());
    }
}
