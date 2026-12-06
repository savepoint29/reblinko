//! Read committed configuration at operation boundaries, across API/worker processes.
//! Cached immutable adapters stay alive while their operations/streams complete.
use super::{LocalStorage, S3Profile, StorageRouter};
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    ports::storage::{
        ObjectStorage, StorageKey, StorageLocation, StorageMetadata, StoragePutOptions,
        StorageRange, StorageStream, StoredObject,
    },
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Mutex;

pub struct LiveStorage {
    pool: PgPool,
    root: String,
    limit: u64,
    cached: Mutex<Option<([u8; 32], Arc<StorageRouter>)>>,
}
#[derive(Deserialize)]
struct SavedProfile {
    id: String,
    identity: String,
    config: S3Profile,
}
impl LiveStorage {
    pub async fn new(pool: PgPool, root: String, limit: u64) -> AppResult<Arc<Self>> {
        let live = Arc::new(Self {
            pool,
            root,
            limit,
            cached: Mutex::new(None),
        });
        live.current().await?;
        Ok(live)
    }
    async fn current(&self) -> AppResult<Arc<StorageRouter>> {
        // Serialize refreshes only; this lock is never held during object I/O.
        let mut cached = self.cached.lock().await;
        // One statement gives a coherent profile/default snapshot at READ COMMITTED.
        let (default, values): (Option<String>, serde_json::Value) = sqlx::query_as(
            "SELECT profile, COALESCE((SELECT jsonb_agg(jsonb_build_object('id',id,'identity',identity,'config',config) ORDER BY id) FROM storage_profiles),'[]'::jsonb) FROM storage_upload_default WHERE id=1"
        ).fetch_one(&self.pool).await.map_err(|_| AppError::unavailable("storage configuration", "database operation failed"))?;
        let bytes = serde_json::to_vec(&(&default, &values)).map_err(|_| invalid())?;
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        if let Some((old, router)) = cached.as_ref()
            && *old == digest
        {
            return Ok(router.clone());
        }
        let saved: Vec<SavedProfile> = serde_json::from_value(values).map_err(|_| invalid())?;
        let mut stores = BTreeMap::new();
        let mut prefix = String::new();
        for row in saved {
            if row.config.id != row.id || row.config.identity()? != row.identity {
                return Err(invalid());
            }
            if Some(&row.id) == default.as_ref() {
                prefix = row.config.upload_prefix.clone();
            }
            stores.insert(row.id, Arc::new(row.config.build(self.limit)?));
        }
        let router = Arc::new(StorageRouter::new(
            Arc::new(LocalStorage::new(&self.root, self.limit)),
            stores,
            default,
            prefix,
        )?);
        *cached = Some((digest, router.clone()));
        Ok(router)
    }
}
fn invalid() -> AppError {
    AppError::Configuration("invalid storage profile configuration".into())
}
#[async_trait]
impl ObjectStorage for LiveStorage {
    async fn snapshot(&self) -> AppResult<Option<Arc<dyn ObjectStorage>>> {
        Ok(Some(self.current().await?))
    }
    fn upload_path(&self, _key: &StorageKey) -> AppResult<String> {
        Err(AppError::Configuration(
            "live storage requires an operation snapshot".into(),
        ))
    }
    fn key_for_path(&self, path: &str) -> AppResult<StorageKey> {
        let location = StorageLocation::parse(path)?;
        match location.profile() {
            Some(id) => {
                if location.key().segments().next() == Some(".blinko-staging") {
                    return Err(AppError::InvalidInput("reserved storage namespace".into()));
                }
                StorageKey::parse(format!("s3/{id}/{}", location.key()))
            }
            None => StorageKey::parse(format!("local/{}", location.key())),
        }
    }
    fn max_object_bytes(&self) -> Option<u64> {
        Some(self.limit)
    }
    async fn put(
        &self,
        key: &StorageKey,
        body: StorageStream,
        options: StoragePutOptions,
    ) -> AppResult<StorageMetadata> {
        self.current().await?.put(key, body, options).await
    }
    async fn get(&self, key: &StorageKey) -> AppResult<StoredObject> {
        self.current().await?.get(key).await
    }
    async fn get_range(&self, key: &StorageKey, range: StorageRange) -> AppResult<StoredObject> {
        self.current().await?.get_range(key, range).await
    }
    async fn ensure_empty_marker(&self, key: &StorageKey) -> AppResult<()> {
        self.current().await?.ensure_empty_marker(key).await
    }
    async fn move_object(&self, source: &StorageKey, target: &StorageKey) -> AppResult<()> {
        self.current().await?.move_object(source, target).await
    }
    async fn delete(&self, key: &StorageKey) -> AppResult<bool> {
        self.current().await?.delete(key).await
    }
    async fn exists(&self, key: &StorageKey) -> AppResult<bool> {
        self.current().await?.exists(key).await
    }
    async fn metadata(&self, key: &StorageKey) -> AppResult<StorageMetadata> {
        self.current().await?.metadata(key).await
    }
    async fn health(&self) -> AppResult<()> {
        self.current().await?.health().await
    }
}
