use blinko_core::{AppError, AppResult, ports::storage::StorageKey};
use serde::{Deserialize, Serialize};

pub const LOCAL_PREFIX: &str = "/api/file/";
pub const S3_PREFIX: &str = "/api/s3file/";
pub const LEGACY_STREAM_THRESHOLD_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LegacyStoragePath {
    Local(StorageKey),
    S3(String),
}

pub fn parse_api_path(path: &str) -> AppResult<LegacyStoragePath> {
    if let Some(key) = path.strip_prefix(LOCAL_PREFIX) {
        return StorageKey::parse(key.to_owned()).map(LegacyStoragePath::Local);
    }
    if let Some(key) = path.strip_prefix(S3_PREFIX) {
        validate_s3_key(key)?;
        return Ok(LegacyStoragePath::S3(key.to_owned()));
    }
    Err(AppError::InvalidInput(
        "legacy storage path must start with /api/file/ or /api/s3file/".to_owned(),
    ))
}

pub fn local_path_from_capture(path: &str) -> AppResult<(String, StorageKey)> {
    let key = StorageKey::parse(path.trim_start_matches('/').to_owned())?;
    Ok((format!("{LOCAL_PREFIX}{}", key.as_str()), key))
}

#[must_use]
pub fn folder_to_prefix(folder: &str) -> String {
    folder
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

#[must_use]
pub fn prefix_to_folder(prefix: &str) -> String {
    prefix
        .split(',')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

pub fn validate_legacy_name(name: &str) -> AppResult<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(',')
        || name.chars().any(char::is_control)
    {
        return Err(AppError::InvalidInput(
            "invalid legacy attachment name".to_owned(),
        ));
    }
    Ok(())
}

fn validate_s3_key(key: &str) -> AppResult<()> {
    if key.is_empty()
        || key.contains("..")
        || key.contains("\\..")
        || key.contains("/..")
        || key.chars().any(char::is_control)
    {
        return Err(AppError::InvalidInput("invalid S3 storage key".to_owned()));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LegacyAttachmentListInput {
    pub page: u32,
    pub size: u32,
    pub search_text: String,
    pub folder: Option<String>,
}

impl Default for LegacyAttachmentListInput {
    fn default() -> Self {
        Self {
            page: 1,
            size: 10,
            search_text: String::new(),
            folder: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyCreateFolderInput {
    pub folder_name: String,
    pub parent_folder: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRenameAttachmentInput {
    pub id: Option<i64>,
    pub new_name: String,
    pub is_folder: Option<bool>,
    pub old_folder_path: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyMoveAttachmentInput {
    pub source_ids: Vec<i64>,
    pub target_folder: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyDeleteAttachmentInput {
    pub id: Option<i64>,
    pub is_folder: Option<bool>,
    pub folder_path: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyDeleteManyAttachmentsInput {
    pub ids: Vec<i64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyFileDeleteInput {
    pub attachment_path: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_local_paths_round_trip() {
        let LegacyStoragePath::Local(key) =
            parse_api_path("/api/file/folder1/example.txt").expect("local path")
        else {
            panic!("expected local path");
        };
        assert_eq!(key.as_str(), "folder1/example.txt");
        assert_eq!(folder_to_prefix("folder1/nested"), "folder1,nested");
        assert_eq!(prefix_to_folder("folder1,nested"), "folder1/nested");
    }

    #[test]
    fn rejects_traversal_and_ambiguous_names() {
        assert!(parse_api_path("/api/file/../secret").is_err());
        assert!(parse_api_path("/api/s3file/../secret").is_err());
        assert!(validate_legacy_name("a/b").is_err());
        assert!(validate_legacy_name("a,b").is_err());
    }
}
