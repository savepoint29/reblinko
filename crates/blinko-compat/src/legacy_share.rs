use blinko_core::domain::share::{PublicShareListQuery, ShareNoteRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::legacy_api::LegacyApiError;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LegacyShareNoteInput {
    pub id: i64,
    pub is_cancel: bool,
    pub password: Option<String>,
    pub expire_at: Option<Value>,
}

impl LegacyShareNoteInput {
    pub fn into_core(self) -> Result<(i64, ShareNoteRequest), LegacyApiError> {
        Ok((
            self.id,
            ShareNoteRequest {
                is_cancel: self.is_cancel,
                password: self.password,
                expire_at: legacy_expire_at(self.expire_at)?,
            },
        ))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LegacyPublicShareListInput {
    pub page: u32,
    pub size: u32,
    pub search_text: String,
}

impl Default for LegacyPublicShareListInput {
    fn default() -> Self {
        Self {
            page: 1,
            size: 30,
            search_text: String::new(),
        }
    }
}

impl From<LegacyPublicShareListInput> for PublicShareListQuery {
    fn from(value: LegacyPublicShareListInput) -> Self {
        Self {
            page: value.page,
            size: value.size,
            search_text: value.search_text,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyPublicShareDetailInput {
    pub share_encrypted_url: String,
    pub password: Option<String>,
}

fn legacy_expire_at(value: Option<Value>) -> Result<Option<String>, LegacyApiError> {
    match value {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(LegacyApiError::Invalid("expireAt")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_defaults_preserve_optional_fields() {
        let (id, request) = LegacyShareNoteInput {
            id: 42,
            ..LegacyShareNoteInput::default()
        }
        .into_core()
        .expect("share input");
        assert_eq!(id, 42);
        assert!(!request.is_cancel);
        assert_eq!(request.password, None);
        assert_eq!(request.expire_at, None);
    }

    #[test]
    fn share_date_accepts_superjson_wire_string() {
        let (_, request) = LegacyShareNoteInput {
            id: 7,
            password: Some("123456".to_owned()),
            expire_at: Some(Value::String("2026-12-31T00:00:00.000Z".to_owned())),
            ..LegacyShareNoteInput::default()
        }
        .into_core()
        .expect("share input");
        assert_eq!(request.password.as_deref(), Some("123456"));
        assert_eq!(
            request.expire_at.as_deref(),
            Some("2026-12-31T00:00:00.000Z")
        );
    }
}
