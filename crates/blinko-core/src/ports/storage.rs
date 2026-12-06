use std::{fmt, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;

use crate::{AppError, AppResult};

pub type StorageStream = Pin<Box<dyn Stream<Item = AppResult<Bytes>> + Send + 'static>>;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct StorageKey(String);

impl StorageKey {
    pub fn parse(value: impl Into<String>) -> AppResult<Self> {
        let value = value.into();
        validate_storage_key(&value)?;
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }
}

impl fmt::Display for StorageKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A persisted resource location. URL decoding belongs to the HTTP boundary only.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageLocation {
    prefix: String,
    profile: Option<String>,
    key: StorageKey,
}
impl StorageLocation {
    pub fn parse(path: &str) -> AppResult<Self> {
        let (prefix, profile, raw) = if let Some(key) = path.strip_prefix("/api/file/") {
            ("/api/file/".to_owned(), None, key)
        } else if let Some(key) = path.strip_prefix("/api/s3file/") {
            ("/api/s3file/".to_owned(), Some("legacy".to_owned()), key)
        } else if let Some(rest) = path.strip_prefix("/api/storage/") {
            let (profile, key) = rest
                .split_once('/')
                .ok_or_else(|| AppError::InvalidInput("missing storage profile/key".into()))?;
            validate_profile(profile)?;
            (
                format!("/api/storage/{profile}/"),
                Some(profile.to_owned()),
                key,
            )
        } else {
            return Err(AppError::InvalidInput(
                "unsupported resource location".into(),
            ));
        };
        Ok(Self {
            prefix,
            profile,
            key: StorageKey::parse(raw)?,
        })
    }
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }
    pub fn key(&self) -> &StorageKey {
        &self.key
    }
    pub fn with_key(&self, key: &str) -> AppResult<String> {
        Ok(format!("{}{}", self.prefix, StorageKey::parse(key)?))
    }
}
pub fn validate_profile(profile: &str) -> AppResult<()> {
    if profile.is_empty()
        || profile.len() > 64
        || !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AppError::InvalidInput("invalid storage profile".into()));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StoragePutOptions {
    pub expected_size: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StorageRange {
    pub start: u64,
    pub end_inclusive: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageMetadata {
    pub key: StorageKey,
    pub size: u64,
    pub modified_at_millis: Option<i64>,
}

pub struct StoredObject {
    pub metadata: StorageMetadata,
    pub body: StorageStream,
}

#[async_trait]
pub trait ObjectStorage: Send + Sync {
    /// Pin configuration for a complete operation. Static adapters return None.
    /// A live provider returns an immutable adapter retained across awaits/streams.
    async fn snapshot(&self) -> AppResult<Option<Arc<dyn ObjectStorage>>> {
        Ok(None)
    }

    fn upload_path(&self, key: &StorageKey) -> AppResult<String> {
        Ok(format!("/api/file/{key}"))
    }
    fn key_for_path(&self, path: &str) -> AppResult<StorageKey> {
        let location = StorageLocation::parse(path)?;
        if location.profile().is_some() {
            return Err(AppError::InvalidInput(
                "remote storage is not configured".into(),
            ));
        }
        Ok(location.key)
    }

    fn max_object_bytes(&self) -> Option<u64> {
        None
    }

    async fn put(
        &self,
        key: &StorageKey,
        body: StorageStream,
        options: StoragePutOptions,
    ) -> AppResult<StorageMetadata>;

    async fn get(&self, key: &StorageKey) -> AppResult<StoredObject>;

    async fn get_range(&self, key: &StorageKey, range: StorageRange) -> AppResult<StoredObject>;

    /// Create a zero-byte folder sentinel without overwriting an existing object.
    async fn ensure_empty_marker(&self, _key: &StorageKey) -> AppResult<()> {
        Err(AppError::unavailable(
            "storage",
            "folder markers are unsupported",
        ))
    }

    async fn move_object(&self, source: &StorageKey, target: &StorageKey) -> AppResult<()>;

    async fn delete(&self, key: &StorageKey) -> AppResult<bool>;

    async fn exists(&self, key: &StorageKey) -> AppResult<bool>;

    async fn metadata(&self, key: &StorageKey) -> AppResult<StorageMetadata>;

    async fn health(&self) -> AppResult<()>;

    async fn signed_url(
        &self,
        _key: &StorageKey,
        _expires_in: Duration,
    ) -> AppResult<Option<String>> {
        Ok(None)
    }
}

fn validate_storage_key(value: &str) -> AppResult<()> {
    if value.is_empty() {
        return Err(AppError::InvalidInput(
            "storage key must not be empty".to_owned(),
        ));
    }
    if value.starts_with('/') || value.starts_with('\\') {
        return Err(AppError::InvalidInput(
            "storage key must be relative".to_owned(),
        ));
    }
    if value.contains('\\') {
        return Err(AppError::InvalidInput(
            "storage key must use forward slashes".to_owned(),
        ));
    }
    if value.contains('\0') || value.chars().any(|ch| ch.is_control()) {
        return Err(AppError::InvalidInput(
            "storage key contains control characters".to_owned(),
        ));
    }
    if value.contains(':') {
        return Err(AppError::InvalidInput(
            "storage key contains a reserved path character".to_owned(),
        ));
    }

    for segment in value.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(AppError::InvalidInput(
                "storage key contains an invalid path segment".to_owned(),
            ));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::StorageKey;

    #[test]
    fn storage_key_accepts_nested_unicode_and_folder_markers() {
        assert_eq!(
            StorageKey::parse("folder1/挽救计划.epub")
                .expect("unicode key")
                .as_str(),
            "folder1/挽救计划.epub"
        );
        assert_eq!(
            StorageKey::parse("folder1/.folder")
                .expect("folder marker")
                .as_str(),
            "folder1/.folder"
        );
    }

    #[test]
    fn storage_key_rejects_absolute_traversal_and_windows_forms() {
        for value in [
            "",
            "/absolute/file.txt",
            "../escape.txt",
            "folder/../escape.txt",
            "folder/./file.txt",
            "folder//file.txt",
            r"folder\file.txt",
            "C:/escape.txt",
        ] {
            assert!(
                StorageKey::parse(value).is_err(),
                "{value} must be rejected"
            );
        }
    }
}
