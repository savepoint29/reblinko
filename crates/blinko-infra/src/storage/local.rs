use std::{
    io::{ErrorKind, SeekFrom},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    ports::storage::{
        ObjectStorage, StorageKey, StorageMetadata, StoragePutOptions, StorageRange, StorageStream,
        StoredObject,
    },
};
use futures_util::StreamExt;
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

pub const DEFAULT_LOCAL_STORAGE_ROOT: &str = "/data/blinko/files";
const READ_CHUNK_SIZE: usize = 64 * 1024;

/// Maps one storage-key segment to a name the host file system accepts.
///
/// Keys are derived from URL paths, where `?`, `<` and friends are ordinary
/// characters. NTFS rejects several of them outright, so writing a key ending in
/// `literal-1?tail.bin` fails with `os error 123` (invalid name) and the attachment
/// can never be stored. Escaping is confined to the characters Windows actually
/// forbids and is a no-op everywhere else: the Linux layout stays byte-identical so
/// existing objects keep resolving, and no such object can exist on Windows because
/// the write always failed, so there is nothing to migrate.
#[cfg(windows)]
fn host_segment(segment: &str) -> String {
    const FORBIDDEN: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];
    let characters: Vec<char> = segment.chars().collect();
    let last = characters.len().saturating_sub(1);
    let mut escaped = String::with_capacity(segment.len() + 8);
    for (index, character) in characters.iter().copied().enumerate() {
        // `%` is escaped too, otherwise `%3F` written by hand and `?` would collide.
        let forbidden = character == '%'
        || FORBIDDEN.contains(&character)
        || (character as u32) < 0x20
        // Windows strips trailing dots and spaces, which would merge distinct keys.
        || (index == last && (character == '.' || character == ' '));
        if forbidden {
            escaped.push_str(&format!("%{:02X}", character as u32));
        } else {
            escaped.push(character);
        }
    }
    // Reserved device names are unusable as file names with or without an extension.
    let stem = escaped.split('.').next().unwrap_or_default();
    let reserved = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
    ) || {
        let upper = stem.to_ascii_uppercase();
        (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] != b'0'
    };
    if reserved {
        return format!("%{:02X}{}", escaped.as_bytes()[0], &escaped[1..]);
    }
    escaped
}

#[cfg(not(windows))]
fn host_segment(segment: &str) -> String {
    segment.to_owned()
}

#[derive(Clone, Debug)]
pub struct LocalStorage {
    root: PathBuf,
    max_object_bytes: u64,
}

impl LocalStorage {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, max_object_bytes: u64) -> Self {
        Self {
            root: root.into(),
            max_object_bytes,
        }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn max_object_bytes(&self) -> u64 {
        self.max_object_bytes
    }

    async fn canonical_root(&self) -> AppResult<PathBuf> {
        fs::create_dir_all(&self.root).await.map_err(storage_io)?;
        fs::canonicalize(&self.root).await.map_err(storage_io)
    }

    async fn destination_for_write(&self, key: &StorageKey) -> AppResult<(PathBuf, PathBuf)> {
        let root = self.canonical_root().await?;
        let mut segments = key.segments().peekable();
        let mut parent = root.clone();

        while let Some(segment) = segments.next() {
            let host = host_segment(segment);
            if segments.peek().is_none() {
                let destination = parent.join(host);
                if let Ok(metadata) = fs::symlink_metadata(&destination).await
                    && metadata.file_type().is_symlink()
                {
                    return Err(AppError::InvalidInput(
                        "storage destination must not be a symlink".to_owned(),
                    ));
                }
                return Ok((parent, destination));
            }

            parent.push(host);
            match fs::symlink_metadata(&parent).await {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() {
                        return Err(AppError::InvalidInput(
                            "storage path must not traverse a symlink".to_owned(),
                        ));
                    }
                    if !metadata.is_dir() {
                        return Err(AppError::InvalidInput(
                            "storage parent path is not a directory".to_owned(),
                        ));
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    fs::create_dir(&parent).await.map_err(storage_io)?;
                    let metadata = fs::symlink_metadata(&parent).await.map_err(storage_io)?;
                    if metadata.file_type().is_symlink() || !metadata.is_dir() {
                        return Err(AppError::InvalidInput(
                            "storage parent path is unsafe".to_owned(),
                        ));
                    }
                }
                Err(error) => return Err(storage_io(error)),
            }
        }

        Err(AppError::InvalidInput(
            "storage key must contain a filename".to_owned(),
        ))
    }

    async fn resolve_existing(&self, key: &StorageKey) -> AppResult<PathBuf> {
        let root = self.canonical_root().await?;
        let lexical = key.segments().fold(root.clone(), |path, segment| {
            path.join(host_segment(segment))
        });

        let metadata = fs::symlink_metadata(&lexical).await.map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                AppError::NotFound("storage object not found".to_owned())
            } else {
                storage_io(error)
            }
        })?;
        if metadata.file_type().is_symlink() {
            return Err(AppError::InvalidInput(
                "storage object must not be a symlink".to_owned(),
            ));
        }

        let resolved = fs::canonicalize(&lexical).await.map_err(storage_io)?;
        if !resolved.starts_with(&root) {
            return Err(AppError::InvalidInput(
                "storage path resolves outside configured root".to_owned(),
            ));
        }
        let resolved_metadata = fs::metadata(&resolved).await.map_err(storage_io)?;
        if !resolved_metadata.is_file() {
            return Err(AppError::InvalidInput(
                "storage object is not a regular file".to_owned(),
            ));
        }
        Ok(resolved)
    }

    async fn metadata_for_path(&self, key: &StorageKey, path: &Path) -> AppResult<StorageMetadata> {
        let metadata = fs::metadata(path).await.map_err(storage_io)?;
        let modified_at_millis = metadata.modified().ok().and_then(system_time_millis);
        Ok(StorageMetadata {
            key: key.clone(),
            size: metadata.len(),
            modified_at_millis,
        })
    }

    async fn cleanup_temp(path: &Path) {
        if let Err(error) = fs::remove_file(path).await
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), %error, "failed to remove local storage temp file");
        }
    }
}

#[async_trait]
impl ObjectStorage for LocalStorage {
    fn max_object_bytes(&self) -> Option<u64> {
        Some(self.max_object_bytes)
    }

    async fn put(
        &self,
        key: &StorageKey,
        mut body: StorageStream,
        options: StoragePutOptions,
    ) -> AppResult<StorageMetadata> {
        if self.max_object_bytes == 0 {
            return Err(AppError::Configuration(
                "local storage max_object_bytes must be greater than zero".to_owned(),
            ));
        }
        if options
            .expected_size
            .is_some_and(|size| size > self.max_object_bytes)
        {
            return Err(AppError::InvalidInput(format!(
                "storage object exceeds configured {} byte limit",
                self.max_object_bytes
            )));
        }

        let (parent, destination) = self.destination_for_write(key).await?;
        let temp = parent.join(format!(".blinko-upload-{}.tmp", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .await
            .map_err(storage_io)?;

        let write_result = async {
            let mut written = 0_u64;
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                written = written
                    .checked_add(u64::try_from(chunk.len()).map_err(|_| {
                        AppError::InvalidInput("storage chunk length overflow".to_owned())
                    })?)
                    .ok_or_else(|| AppError::InvalidInput("storage size overflow".to_owned()))?;

                if written > self.max_object_bytes {
                    return Err(AppError::InvalidInput(format!(
                        "storage object exceeds configured {} byte limit",
                        self.max_object_bytes
                    )));
                }
                if options
                    .expected_size
                    .is_some_and(|expected| written > expected)
                {
                    return Err(AppError::InvalidInput(
                        "storage stream exceeded declared size".to_owned(),
                    ));
                }

                file.write_all(&chunk).await.map_err(storage_io)?;
            }

            if options
                .expected_size
                .is_some_and(|expected| expected != written)
            {
                return Err(AppError::InvalidInput(
                    "storage stream size does not match declared size".to_owned(),
                ));
            }

            file.flush().await.map_err(storage_io)?;
            file.sync_all().await.map_err(storage_io)?;
            drop(file);

            fs::rename(&temp, &destination).await.map_err(storage_io)?;
            sync_parent_directory(&parent).await?;
            self.metadata_for_path(key, &destination).await
        }
        .await;

        if write_result.is_err() {
            Self::cleanup_temp(&temp).await;
        }
        write_result
    }

    async fn get(&self, key: &StorageKey) -> AppResult<StoredObject> {
        let path = self.resolve_existing(key).await?;
        let metadata = self.metadata_for_path(key, &path).await?;
        let file = File::open(path).await.map_err(storage_io)?;
        let body = ReaderStream::with_capacity(file, READ_CHUNK_SIZE)
            .map(|chunk| chunk.map_err(storage_io));

        Ok(StoredObject {
            metadata,
            body: Box::pin(body),
        })
    }

    async fn get_range(&self, key: &StorageKey, range: StorageRange) -> AppResult<StoredObject> {
        let path = self.resolve_existing(key).await?;
        let metadata = self.metadata_for_path(key, &path).await?;
        if range.start > range.end_inclusive || range.end_inclusive >= metadata.size {
            return Err(AppError::InvalidInput(
                "storage byte range is invalid".to_owned(),
            ));
        }

        let mut file = File::open(path).await.map_err(storage_io)?;
        file.seek(SeekFrom::Start(range.start))
            .await
            .map_err(storage_io)?;
        let length = range.end_inclusive - range.start + 1;
        let body = ReaderStream::with_capacity(file.take(length), READ_CHUNK_SIZE)
            .map(|chunk| chunk.map_err(storage_io));

        Ok(StoredObject {
            metadata,
            body: Box::pin(body),
        })
    }

    async fn ensure_empty_marker(&self, key: &StorageKey) -> AppResult<()> {
        if !key.as_str().ends_with("/.folder") {
            return Err(AppError::InvalidInput("invalid folder marker key".into()));
        }
        let (parent, path) = self.destination_for_write(key).await?;
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(file) => {
                file.sync_all().await.map_err(storage_io)?;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let metadata = fs::symlink_metadata(&path).await.map_err(storage_io)?;
                if !metadata.is_file() || metadata.len() != 0 {
                    return Err(AppError::InvalidInput(
                        "existing folder marker is not an empty regular file".into(),
                    ));
                }
            }
            Err(error) => return Err(storage_io(error)),
        }
        sync_parent_directory(&parent).await
    }

    async fn move_object(&self, source: &StorageKey, target: &StorageKey) -> AppResult<()> {
        let source_path = self.resolve_existing(source).await?;
        let (target_parent, target_path) = self.destination_for_write(target).await?;
        match fs::symlink_metadata(&target_path).await {
            Ok(_) => {
                return Err(AppError::InvalidInput(
                    "storage destination already exists".to_owned(),
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(storage_io(error)),
        }

        let source_parent = source_path
            .parent()
            .ok_or_else(|| AppError::Internal("storage source has no parent".to_owned()))?
            .to_owned();
        // Atomic no-replace publication: an interrupted removal leaves both names,
        // which the relocation journal can reconcile by checksum.
        fs::hard_link(&source_path, &target_path)
            .await
            .map_err(storage_io)?;
        sync_parent_directory(&target_parent).await?;
        fs::remove_file(&source_path).await.map_err(storage_io)?;
        sync_parent_directory(&target_parent).await?;
        if source_parent != target_parent {
            sync_parent_directory(&source_parent).await?;
        }
        Ok(())
    }

    async fn delete(&self, key: &StorageKey) -> AppResult<bool> {
        let path = match self.resolve_existing(key).await {
            Ok(path) => path,
            Err(AppError::NotFound(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
        fs::remove_file(&path).await.map_err(storage_io)?;
        sync_parent_directory(
            path.parent()
                .ok_or_else(|| AppError::Internal("storage file has no parent".into()))?,
        )
        .await?;
        Ok(true)
    }

    async fn exists(&self, key: &StorageKey) -> AppResult<bool> {
        match self.resolve_existing(key).await {
            Ok(_) => Ok(true),
            Err(AppError::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn metadata(&self, key: &StorageKey) -> AppResult<StorageMetadata> {
        let path = self.resolve_existing(key).await?;
        self.metadata_for_path(key, &path).await
    }

    async fn health(&self) -> AppResult<()> {
        let root = self.canonical_root().await?;
        let probe = root.join(format!(".blinko-health-{}", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&probe)
            .await
            .map_err(storage_io)?;
        file.write_all(b"ok").await.map_err(storage_io)?;
        file.flush().await.map_err(storage_io)?;
        file.sync_all().await.map_err(storage_io)?;
        drop(file);
        fs::remove_file(&probe).await.map_err(storage_io)?;
        sync_parent_directory(&root).await
    }
}

fn storage_io(error: std::io::Error) -> AppError {
    AppError::unavailable("local storage", error.to_string())
}

fn system_time_millis(value: SystemTime) -> Option<i64> {
    value
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
}

#[cfg(unix)]
async fn sync_parent_directory(parent: &Path) -> AppResult<()> {
    let parent = parent.to_owned();
    tokio::task::spawn_blocking(move || {
        std::fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(storage_io)
    })
    .await
    .map_err(|error| AppError::Internal(format!("local storage sync task failed: {error}")))?
}

#[cfg(not(unix))]
async fn sync_parent_directory(_parent: &Path) -> AppResult<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn key(raw: &str) -> StorageKey {
        StorageKey::parse(raw.to_owned()).expect("key parses")
    }

    fn body(text: &'static [u8]) -> StorageStream {
        Box::pin(futures_util::stream::once(async move {
            Ok(Bytes::from_static(text))
        }))
    }

    async fn read(storage: &LocalStorage, key: &StorageKey) -> Vec<u8> {
        let mut object = storage.get(key).await.expect("object reads back");
        let mut collected = Vec::new();
        while let Some(chunk) = object.body.next().await {
            collected.extend_from_slice(&chunk.expect("chunk"));
        }
        collected
    }

    #[tokio::test]
    async fn stores_keys_whose_segments_are_illegal_on_the_host() {
        let root = std::env::temp_dir().join(format!("blinko-local-{}", uuid::Uuid::new_v4()));
        let storage = LocalStorage::new(&root, 1 << 20);

        // `?` is legal in a URL and illegal on NTFS; before this was escaped the write
        // failed with os error 123 and the attachment could never be stored.
        for (raw, text) in [
            ("local/api/file/literal-1?tail%23.bin", b"exact".as_slice()),
            ("local/api/file/trailing.", b"dot".as_slice()),
        ] {
            let target = key(raw);
            storage
                .put(
                    &target,
                    body(text),
                    StoragePutOptions {
                        expected_size: Some(text.len() as u64),
                    },
                )
                .await
                .expect("write succeeds on every platform");
            assert_eq!(read(&storage, &target).await, text, "roundtrip for {raw}");
        }

        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn escaped_and_literal_segments_stay_distinct() {
        let root = std::env::temp_dir().join(format!("blinko-local-{}", uuid::Uuid::new_v4()));
        let storage = LocalStorage::new(&root, 1 << 20);
        let literal = key("local/api/file/a?b.bin");
        let percent = key("local/api/file/a%3Fb.bin");
        for (target, text) in [
            (&literal, b"literal".as_slice()),
            (&percent, b"percent".as_slice()),
        ] {
            storage
                .put(
                    target,
                    body(text),
                    StoragePutOptions {
                        expected_size: Some(text.len() as u64),
                    },
                )
                .await
                .expect("write");
        }
        assert_eq!(read(&storage, &literal).await, b"literal");
        assert_eq!(read(&storage, &percent).await, b"percent");
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[cfg(windows)]
    #[test]
    fn escapes_only_what_windows_forbids() {
        assert_eq!(host_segment("literal-1?tail.bin"), "literal-1%3Ftail.bin");
        assert_eq!(host_segment("a%3Fb"), "a%253Fb");
        assert_eq!(host_segment("plain-name_1.bin"), "plain-name_1.bin");
        assert_eq!(host_segment("trailing."), "trailing%2E");
        assert_eq!(host_segment("CON"), "%43ON");
        assert_eq!(host_segment("com1.txt"), "%63om1.txt");
    }

    #[cfg(not(windows))]
    #[test]
    fn leaves_segments_untouched_off_windows() {
        // The on-disk layout must not move on hosts that accept these names, or every
        // existing object would need migrating.
        assert_eq!(host_segment("literal-1?tail.bin"), "literal-1?tail.bin");
        assert_eq!(host_segment("a%3Fb"), "a%3Fb");
    }
}
