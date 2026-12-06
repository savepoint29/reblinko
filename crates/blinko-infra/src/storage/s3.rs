//! S3/R2 transport. SDK errors never escape: they may contain signed URLs.
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    ports::storage::{
        ObjectStorage, StorageKey, StorageMetadata, StoragePutOptions, StorageRange, StorageStream,
        StoredObject,
    },
};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use object_store::{
    GetOptions, GetRange, ObjectStore, ObjectStoreExt, PutMode, PutOptions, path::Path,
};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
const PART: usize = 5 * 1024 * 1024;
fn error(e: object_store::Error) -> AppError {
    match e {
        object_store::Error::NotFound { .. } => {
            AppError::NotFound("storage object not found".into())
        }
        object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. } => {
            AppError::InvalidInput("storage destination exists or changed".into())
        }
        _ => AppError::unavailable("s3", "object operation failed"),
    }
}
pub struct S3Storage {
    store: Arc<dyn ObjectStore>,
    limit: u64,
}
impl S3Storage {
    pub fn from_store(store: Arc<dyn ObjectStore>, limit: u64) -> Self {
        Self { store, limit }
    }
    fn path(key: &StorageKey) -> AppResult<Path> {
        if key.segments().next() == Some(".blinko-staging") {
            return Err(AppError::InvalidInput("reserved storage namespace".into()));
        }
        Path::parse(key.as_str()).map_err(|_| AppError::InvalidInput("invalid object key".into()))
    }
    async fn read(&self, key: &StorageKey, range: Option<StorageRange>) -> AppResult<StoredObject> {
        let mut options = GetOptions::default();
        if let Some(r) = range {
            if r.start > r.end_inclusive {
                return Err(AppError::InvalidInput("invalid range".into()));
            }
            options.range = Some(GetRange::Bounded(
                r.start
                    ..r.end_inclusive
                        .checked_add(1)
                        .ok_or_else(|| AppError::InvalidInput("range overflow".into()))?,
            ));
        }
        let result = self
            .store
            .get_opts(&Self::path(key)?, options)
            .await
            .map_err(error)?;
        let metadata = StorageMetadata {
            key: key.clone(),
            size: result.meta.size,
            modified_at_millis: Some(result.meta.last_modified.timestamp_millis()),
        };
        Ok(StoredObject {
            metadata,
            body: Box::pin(result.into_stream().map(|r| r.map_err(error))),
        })
    }
    pub async fn is_empty(&self) -> AppResult<bool> {
        Ok(self
            .store
            .list(None)
            .next()
            .await
            .transpose()
            .map_err(error)?
            .is_none())
    }
    async fn fingerprint(&self, key: &StorageKey) -> AppResult<(u64, Vec<u8>)> {
        let mut object = self.get(key).await?;
        let mut size = 0u64;
        let mut hash = Sha256::new();
        while let Some(chunk) = object.body.next().await {
            let chunk = chunk?;
            size = size
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| AppError::InvalidInput("size overflow".into()))?;
            hash.update(chunk);
        }
        Ok((size, hash.finalize().to_vec()))
    }
}
#[async_trait]
impl ObjectStorage for S3Storage {
    fn max_object_bytes(&self) -> Option<u64> {
        Some(self.limit)
    }
    async fn put(
        &self,
        key: &StorageKey,
        mut body: StorageStream,
        options: StoragePutOptions,
    ) -> AppResult<StorageMetadata> {
        if options.expected_size.is_some_and(|n| n > self.limit) {
            return Err(AppError::InvalidInput("upload exceeds limit".into()));
        }
        let target = Self::path(key)?;
        // Publish conditionally from a unique staged multipart object. An error
        // never overwrites an existing destination or exposes partial bytes.
        let stage = Path::from(format!(".blinko-staging/{}", uuid::Uuid::new_v4()));
        let mut upload = self.store.put_multipart(&stage).await.map_err(error)?;
        let result = async {
            let mut buffer = BytesMut::with_capacity(PART);
            let mut size = 0u64;
            while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), body.next())
                .await
                .map_err(|_| AppError::unavailable("s3", "upload stream timeout"))?
            {
                let mut chunk = chunk?;
                size = size
                    .checked_add(chunk.len() as u64)
                    .ok_or_else(|| AppError::InvalidInput("size overflow".into()))?;
                if size > self.limit {
                    return Err(AppError::InvalidInput("upload exceeds limit".into()));
                }
                while !chunk.is_empty() {
                    let n = (PART - buffer.len()).min(chunk.len());
                    buffer.extend_from_slice(&chunk.split_to(n));
                    if buffer.len() == PART {
                        upload
                            .put_part(buffer.split().freeze().into())
                            .await
                            .map_err(error)?;
                    }
                }
            }
            if options.expected_size.is_some_and(|n| n != size) {
                return Err(AppError::InvalidInput("upload size mismatch".into()));
            }
            if !buffer.is_empty() || size == 0 {
                upload
                    .put_part(buffer.freeze().into())
                    .await
                    .map_err(error)?;
            }
            upload.complete().await.map_err(error)?;
            self.store
                .copy_if_not_exists(&stage, &target)
                .await
                .map_err(error)?;
            Ok(size)
        }
        .await;
        if result.is_err() {
            let _ = upload.abort().await;
        }
        // Publication is committed once the conditional copy succeeds. Cleanup
        // must not report a failed upload: callers may compensate by deleting
        // the final object. Bound this best-effort attempt; provider lifecycle
        // or explicit inventory reconciliation handles retained stages and
        // process death. Never log SDK errors (which can contain signed URLs).
        match tokio::time::timeout(Duration::from_secs(5), self.store.delete(&stage)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => tracing::warn!(
                stage = %stage,
                cleanup_outcome = "failed",
                "staged object cleanup pending; use provider lifecycle or inventory reconciliation"
            ),
            Err(_) => tracing::warn!(
                stage = %stage,
                cleanup_outcome = "timeout",
                "staged object cleanup pending; use provider lifecycle or inventory reconciliation"
            ),
        }
        let size = result?;
        Ok(StorageMetadata {
            key: key.clone(),
            size,
            modified_at_millis: None,
        })
    }
    async fn get(&self, key: &StorageKey) -> AppResult<StoredObject> {
        self.read(key, None).await
    }
    async fn get_range(&self, key: &StorageKey, range: StorageRange) -> AppResult<StoredObject> {
        self.read(key, Some(range)).await
    }
    async fn ensure_empty_marker(&self, key: &StorageKey) -> AppResult<()> {
        match self
            .store
            .put_opts(
                &Self::path(key)?,
                Bytes::new().into(),
                PutOptions {
                    mode: PutMode::Create,
                    ..Default::default()
                },
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) if self.metadata(key).await?.size == 0 => Ok(()),
            Err(e) => Err(error(e)),
        }
    }
    async fn move_object(&self, source: &StorageKey, target: &StorageKey) -> AppResult<()> {
        if source == target {
            self.metadata(source).await?;
            return Ok(());
        }
        let before = self.fingerprint(source).await?;
        self.store
            .copy_if_not_exists(&Self::path(source)?, &Self::path(target)?)
            .await
            .map_err(error)?;
        if self.fingerprint(target).await? != before || self.fingerprint(source).await? != before {
            return Err(AppError::InvalidInput(
                "relocation bytes changed; recovery required".into(),
            ));
        }
        self.store.delete(&Self::path(source)?).await.map_err(error)
    }
    async fn delete(&self, key: &StorageKey) -> AppResult<bool> {
        if !self.exists(key).await? {
            return Ok(false);
        }
        self.store.delete(&Self::path(key)?).await.map_err(error)?;
        Ok(true)
    }
    async fn exists(&self, key: &StorageKey) -> AppResult<bool> {
        match self.store.head(&Self::path(key)?).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(error(e)),
        }
    }
    async fn metadata(&self, key: &StorageKey) -> AppResult<StorageMetadata> {
        let meta = self.store.head(&Self::path(key)?).await.map_err(error)?;
        Ok(StorageMetadata {
            key: key.clone(),
            size: meta.size,
            modified_at_millis: Some(meta.last_modified.timestamp_millis()),
        })
    }
    async fn health(&self) -> AppResult<()> {
        self.store
            .list(None)
            .next()
            .await
            .transpose()
            .map_err(error)?;
        Ok(())
    }
}
