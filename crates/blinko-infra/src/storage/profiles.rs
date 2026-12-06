//! Immutable destinations with write-only credentials. No Debug on raw config.
use super::{LocalStorage, S3Storage};
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    ports::storage::{
        ObjectStorage, StorageKey, StorageLocation, StorageMetadata, StoragePutOptions,
        StorageRange, StorageStream, StoredObject, validate_profile,
    },
};
use futures_util::StreamExt;
use object_store::{
    Certificate, ClientOptions, RetryConfig,
    aws::{AmazonS3Builder, S3ConditionalPut, S3CopyIfNotExists},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Profile {
    pub id: String,
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(default)]
    pub upload_prefix: String,
    #[serde(default)]
    pub r2: bool,
    #[serde(default)]
    pub vendor: StorageVendor,
    #[serde(default)]
    pub addressing_style: AddressingStyle,
    #[serde(default)]
    pub public_cdn_origin: Option<String>,
    #[serde(default)]
    pub direct_upload_enabled: bool,
}
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StorageVendor {
    Aws,
    R2,
    Minio,
    #[default]
    Other,
}
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AddressingStyle {
    #[default]
    Path,
    Virtual,
}
pub fn vendor_templates() -> serde_json::Value {
    serde_json::json!({"templates":[
        {"vendor":"aws","region":"us-east-1","addressing_style":"virtual","r2":false},
        {"vendor":"r2","region":"auto","addressing_style":"path","r2":true},
        {"vendor":"minio","region":"us-east-1","addressing_style":"path","r2":false},
        {"vendor":"other","region":"us-east-1","addressing_style":"path","r2":false}
    ]})
}
fn invalid() -> AppError {
    AppError::Configuration("invalid storage profile configuration".into())
}
fn invalid_field(profile: &str, problem: impl std::fmt::Display) -> AppError {
    AppError::Configuration(format!("storage profile '{profile}' is invalid: {problem}"))
}
fn db(_: sqlx::Error) -> AppError {
    AppError::unavailable("storage configuration", "database operation failed")
}
impl S3Profile {
    pub fn validate(&self) -> AppResult<()> {
        validate_profile(&self.id)?;
        if self.id == "local" {
            return Err(invalid_field(
                &self.id,
                "id 'local' is reserved for the built-in local store",
            ));
        }
        let url = url::Url::parse(&self.endpoint)
            .map_err(|error| invalid_field(&self.id, format!("endpoint is not a URL: {error}")))?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if !(url.scheme() == "https" || url.scheme() == "http" && local) {
            return Err(invalid_field(
                &self.id,
                "endpoint must use https (http is only allowed for localhost)",
            ));
        }
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || url.host_str().is_none()
        {
            return Err(invalid_field(
                &self.id,
                format!(
                    "endpoint must be scheme://host only, with no path, credentials, \
                     query or fragment (got path '{}')",
                    url.path()
                ),
            ));
        }
        if self.bucket.is_empty() || self.bucket.len() > 63 {
            return Err(invalid_field(&self.id, "bucket must be 1-63 characters"));
        }
        if !self
            .bucket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return Err(invalid_field(
                &self.id,
                format!(
                    "bucket '{}' may only contain letters, digits, '-' and '.' \
                     (underscores are rejected)",
                    self.bucket
                ),
            ));
        }
        if self.region.is_empty() {
            return Err(invalid_field(
                &self.id,
                "region must not be empty (use 'auto' for Cloudflare R2)",
            ));
        }
        if self.access_key_id.is_empty() {
            return Err(invalid_field(&self.id, "access_key_id must not be empty"));
        }
        if self.secret_access_key.is_empty() {
            return Err(invalid_field(
                &self.id,
                "secret_access_key must not be empty",
            ));
        }
        if let Some(origin) = &self.public_cdn_origin {
            let url = url::Url::parse(origin).map_err(|_| invalid())?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || url.path() != "/"
            {
                return Err(invalid());
            }
        }
        if self.upload_prefix.split('/').next() == Some(".blinko-staging") {
            return Err(invalid_field(
                &self.id,
                "upload_prefix must not start with the reserved '.blinko-staging'",
            ));
        }
        if !self.upload_prefix.is_empty() {
            StorageKey::parse(&self.upload_prefix)?;
        }
        Ok(())
    }
    pub fn identity(&self) -> AppResult<String> {
        self.validate()?;
        let url = url::Url::parse(&self.endpoint).map_err(|_| invalid())?;
        Ok(hex::encode(Sha256::digest(format!(
            "{}\n{}",
            url.as_str().trim_end_matches('/'),
            self.bucket
        ))))
    }
    pub fn safe_view(&self) -> serde_json::Value {
        serde_json::json!({"id":self.id,"endpoint":self.endpoint,"bucket":self.bucket,"region":self.region,"upload_prefix":self.upload_prefix,"r2":self.r2,"vendor":self.vendor,"addressing_style":self.addressing_style,"public_cdn_origin":self.public_cdn_origin,"direct_upload_enabled":self.direct_upload_enabled,"has_credentials":!self.access_key_id.is_empty()&&!self.secret_access_key.is_empty()})
    }
    pub fn build(&self, limit: u64) -> AppResult<S3Storage> {
        Ok(S3Storage::from_store(Arc::new(self.build_store()?), limit))
    }
    pub(crate) fn effective_endpoint(&self) -> AppResult<url::Url> {
        self.validate()?;
        let mut endpoint = url::Url::parse(&self.endpoint).map_err(|_| invalid())?;
        if self.addressing_style == AddressingStyle::Virtual {
            let host = endpoint.host_str().ok_or_else(invalid)?.to_owned();
            let prefix = format!("{}.", self.bucket);
            if !host.starts_with(&prefix) {
                endpoint
                    .set_host(Some(&format!("{prefix}{host}")))
                    .map_err(|_| invalid())?;
            }
        }
        Ok(endpoint)
    }
    pub(crate) fn build_store(&self) -> AppResult<object_store::aws::AmazonS3> {
        let endpoint = self.effective_endpoint()?;
        let mut client = ClientOptions::new()
            .with_timeout(Duration::from_secs(60))
            .with_connect_timeout(Duration::from_secs(10));
        // Respect the managed HTTPS proxy CA without turning off TLS verification.
        if let Some(path) = std::env::var_os("SSL_CERT_FILE") {
            let bytes = std::fs::read(path).map_err(|_| invalid())?;
            for cert in Certificate::from_pem_bundle(&bytes).map_err(|_| invalid())? {
                client = client.with_root_certificate(cert);
            }
        }
        let copy = if self.r2 {
            S3CopyIfNotExists::Header("cf-copy-destination-if-none-match".into(), "*".into())
        } else {
            S3CopyIfNotExists::Multipart
        };
        let store = AmazonS3Builder::new()
            .with_endpoint(endpoint.as_str())
            .with_bucket_name(&self.bucket)
            .with_region(&self.region)
            .with_access_key_id(&self.access_key_id)
            .with_secret_access_key(&self.secret_access_key)
            .with_virtual_hosted_style_request(self.addressing_style == AddressingStyle::Virtual)
            .with_client_options(client)
            .with_allow_http(self.endpoint.starts_with("http://"))
            .with_retry(RetryConfig {
                max_retries: 2,
                retry_timeout: Duration::from_secs(120),
                ..Default::default()
            })
            .with_copy_if_not_exists(copy)
            .with_conditional_put(S3ConditionalPut::ETagMatch)
            .build()
            .map_err(|_| invalid())?;
        Ok(store)
    }
}
pub async fn save_profile(pool: &PgPool, profile: &S3Profile) -> AppResult<()> {
    let identity = profile.identity()?;
    let value = serde_json::to_value(profile).map_err(|_| invalid())?;
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    // Serialize insertion, rotation and upload-default selection.
    sqlx::query("SELECT pg_advisory_xact_lock(101010)")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let old: Option<String> =
        sqlx::query_scalar("SELECT identity FROM storage_profiles WHERE id=$1")
            .bind(&profile.id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    if old.is_some_and(|old| old != identity) {
        return Err(AppError::InvalidInput(
            "storage profile destination is immutable; create a new profile".into(),
        ));
    }
    sqlx::query("INSERT INTO storage_profiles(id,identity,config) VALUES($1,$2,$3) ON CONFLICT(id) DO UPDATE SET config=EXCLUDED.config").bind(&profile.id).bind(identity).bind(value).execute(&mut *tx).await.map_err(db)?;
    tx.commit().await.map_err(db)
}
pub async fn load_profiles(pool: &PgPool) -> AppResult<Vec<S3Profile>> {
    let values: Vec<(String, String, serde_json::Value)> =
        sqlx::query_as("SELECT id,identity,config FROM storage_profiles ORDER BY id")
            .fetch_all(pool)
            .await
            .map_err(db)?;
    values
        .into_iter()
        .map(|(id, identity, config)| {
            let profile: S3Profile = serde_json::from_value(config).map_err(|_| invalid())?;
            if profile.id != id || profile.identity()? != identity {
                return Err(invalid());
            }
            Ok(profile)
        })
        .collect()
}

pub async fn set_default(pool: &PgPool, id: Option<&str>) -> AppResult<()> {
    if let Some(id) = id {
        validate_profile(id)?;
    }
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    sqlx::query("SELECT pg_advisory_xact_lock(101010)")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    if let Some(id) = id {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM storage_profiles WHERE id=$1)")
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if !exists {
            return Err(AppError::InvalidInput("storage profile not found".into()));
        }
    }
    sqlx::query("UPDATE storage_upload_default SET profile=$1 WHERE id=1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)
}
pub async fn default_profile(pool: &PgPool) -> AppResult<Option<String>> {
    sqlx::query_scalar("SELECT profile FROM storage_upload_default WHERE id=1")
        .fetch_one(pool)
        .await
        .map_err(db)
}
pub struct StorageRouter {
    local: Arc<dyn ObjectStorage>,
    profiles: BTreeMap<String, Arc<S3Storage>>,
    default: Option<String>,
    prefix: String,
}
impl StorageRouter {
    pub fn new(
        local: Arc<dyn ObjectStorage>,
        profiles: BTreeMap<String, Arc<S3Storage>>,
        default: Option<String>,
        prefix: String,
    ) -> AppResult<Self> {
        if default
            .as_ref()
            .is_some_and(|id| !profiles.contains_key(id))
        {
            let mut known: Vec<&str> = profiles.keys().map(String::as_str).collect();
            known.sort_unstable();
            return Err(AppError::Configuration(format!(
                "BLINKO_STORAGE_DEFAULT points at '{}' but no such profile exists; \
                 configured profiles: [{}]",
                default.as_deref().unwrap_or_default(),
                known.join(", ")
            )));
        }
        if !prefix.is_empty() {
            StorageKey::parse(&prefix)?;
        }
        Ok(Self {
            local,
            profiles,
            default,
            prefix,
        })
    }
    fn resolve(&self, key: &StorageKey) -> AppResult<(&dyn ObjectStorage, StorageKey)> {
        let (kind, rest) = key.as_str().split_once('/').ok_or_else(invalid)?;
        if kind == "local" {
            return Ok((self.local.as_ref(), StorageKey::parse(rest)?));
        }
        if kind != "s3" {
            return Err(invalid());
        }
        let (profile, key) = rest.split_once('/').ok_or_else(invalid)?;
        let store = self
            .profiles
            .get(profile)
            .ok_or_else(|| AppError::Configuration("storage profile unavailable".into()))?;
        Ok((store.as_ref(), StorageKey::parse(key)?))
    }
    pub async fn remote_destinations_empty(&self) -> AppResult<bool> {
        for store in self.profiles.values() {
            if !store.is_empty().await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub async fn configured_storage(
    pool: &PgPool,
    root: &str,
    limit: u64,
) -> AppResult<Arc<super::LiveStorage>> {
    if let Ok(raw) = std::env::var("BLINKO_STORAGE_PROFILES") {
        if raw.len() > 65536 {
            return Err(AppError::Configuration(
                "BLINKO_STORAGE_PROFILES exceeds 64 KiB".into(),
            ));
        }
        let profiles: Vec<S3Profile> = serde_json::from_str(&raw).map_err(|error| {
            AppError::Configuration(format!(
                "BLINKO_STORAGE_PROFILES must be a JSON array of profile objects \
                 ([{{\"id\":...}}]), not a single object: {error}"
            ))
        })?;
        for profile in profiles {
            save_profile(pool, &profile).await?;
        }
    }
    if let Ok(id) = std::env::var("BLINKO_STORAGE_DEFAULT") {
        set_default(pool, if id == "local" { None } else { Some(&id) }).await?;
    }
    super::LiveStorage::new(pool.clone(), root.to_owned(), limit).await
}
pub async fn read_storage(pool: &PgPool, root: &str, limit: u64) -> AppResult<Arc<StorageRouter>> {
    let profiles = load_profiles(pool).await?;
    let default = default_profile(pool).await?;
    let prefix = profiles
        .iter()
        .find(|p| Some(&p.id) == default.as_ref())
        .map(|p| p.upload_prefix.clone())
        .unwrap_or_default();
    let stores = profiles
        .iter()
        .map(|p| Ok((p.id.clone(), Arc::new(p.build(limit)?))))
        .collect::<AppResult<_>>()?;
    Ok(Arc::new(StorageRouter::new(
        Arc::new(LocalStorage::new(root, limit)),
        stores,
        default,
        prefix,
    )?))
}
#[async_trait]
impl ObjectStorage for StorageRouter {
    fn upload_path(&self, key: &StorageKey) -> AppResult<String> {
        match &self.default {
            None => Ok(format!("/api/file/{key}")),
            Some(id) => Ok(format!(
                "/api/storage/{id}/{}{key}",
                if self.prefix.is_empty() {
                    String::new()
                } else {
                    format!("{}/", self.prefix)
                }
            )),
        }
    }
    fn key_for_path(&self, path: &str) -> AppResult<StorageKey> {
        let location = StorageLocation::parse(path)?;
        if let Some(id) = location.profile() {
            if location.key().segments().next() == Some(".blinko-staging") {
                return Err(AppError::InvalidInput("reserved storage namespace".into()));
            }
            if !self.profiles.contains_key(id) {
                return Err(AppError::Configuration(
                    "storage profile unavailable".into(),
                ));
            }
            StorageKey::parse(format!("s3/{id}/{}", location.key()))
        } else {
            StorageKey::parse(format!("local/{}", location.key()))
        }
    }
    fn max_object_bytes(&self) -> Option<u64> {
        self.local.max_object_bytes()
    }
    async fn put(
        &self,
        key: &StorageKey,
        body: StorageStream,
        options: StoragePutOptions,
    ) -> AppResult<StorageMetadata> {
        let (s, k) = self.resolve(key)?;
        s.put(&k, body, options).await
    }
    async fn get(&self, key: &StorageKey) -> AppResult<StoredObject> {
        let (s, k) = self.resolve(key)?;
        s.get(&k).await
    }
    async fn get_range(&self, key: &StorageKey, range: StorageRange) -> AppResult<StoredObject> {
        let (s, k) = self.resolve(key)?;
        s.get_range(&k, range).await
    }
    async fn ensure_empty_marker(&self, key: &StorageKey) -> AppResult<()> {
        let (s, k) = self.resolve(key)?;
        s.ensure_empty_marker(&k).await
    }
    async fn move_object(&self, source: &StorageKey, target: &StorageKey) -> AppResult<()> {
        let (s, k) = self.resolve(source)?;
        let (t, d) = self.resolve(target)?;
        if std::ptr::eq(s, t) {
            return s.move_object(&k, &d).await;
        }
        // The journal reserves this destination. Adapter put is conditional and
        // never overwrites an object, including an untracked object.
        let expected = transfer_fingerprint(s, &k).await?;
        let source = s.get(&k).await?;
        t.put(
            &d,
            source.body,
            StoragePutOptions {
                expected_size: Some(expected.1),
            },
        )
        .await?;
        if transfer_fingerprint(t, &d).await? != expected {
            return Err(AppError::InvalidInput(
                "transfer destination checksum mismatch; source retained".into(),
            ));
        }
        // Do not remove a source that changed while the stream was copied.
        if transfer_fingerprint(s, &k).await? != expected {
            return Err(AppError::InvalidInput(
                "transfer source checksum changed; manual repair required".into(),
            ));
        }
        s.delete(&k).await?;
        Ok(())
    }
    async fn delete(&self, key: &StorageKey) -> AppResult<bool> {
        let (s, k) = self.resolve(key)?;
        s.delete(&k).await
    }
    async fn exists(&self, key: &StorageKey) -> AppResult<bool> {
        let (s, k) = self.resolve(key)?;
        s.exists(&k).await
    }
    async fn metadata(&self, key: &StorageKey) -> AppResult<StorageMetadata> {
        let (s, k) = self.resolve(key)?;
        s.metadata(&k).await
    }
    async fn health(&self) -> AppResult<()> {
        self.local.health().await?;
        for s in self.profiles.values() {
            s.health().await?;
        }
        Ok(())
    }
}

async fn transfer_fingerprint(
    storage: &dyn ObjectStorage,
    key: &StorageKey,
) -> AppResult<(String, u64)> {
    let mut object = storage.get(key).await?;
    let mut sha = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = object.body.next().await {
        let chunk = chunk?;
        size = size
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| AppError::InvalidInput("file size overflow".into()))?;
        sha.update(chunk);
    }
    Ok((hex::encode(sha.finalize()), size))
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;
    use object_store::signer::Signer;
    #[tokio::test]
    async fn virtual_host_style_uses_bucket_in_hostname() {
        let mut p = S3Profile {
            id: "aws".into(),
            endpoint: "https://s3.us-east-1.amazonaws.com".into(),
            bucket: "blinko-example".into(),
            region: "us-east-1".into(),
            access_key_id: "fixture".into(),
            secret_access_key: "fixture".into(),
            addressing_style: AddressingStyle::Virtual,
            ..Default::default()
        };
        let url = p
            .build_store()
            .unwrap()
            .signed_url(
                reqwest::Method::GET,
                &object_store::path::Path::from("x%20/中文.png"),
                Duration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(
            url.host_str(),
            Some("blinko-example.s3.us-east-1.amazonaws.com")
        );
        assert!(!url.path().starts_with("/blinko-example/"));
        p.addressing_style = AddressingStyle::Path;
        let url = p
            .build_store()
            .unwrap()
            .signed_url(
                reqwest::Method::GET,
                &object_store::path::Path::from("fixture"),
                Duration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(url.host_str(), Some("s3.us-east-1.amazonaws.com"));
        assert_eq!(url.path(), "/blinko-example/fixture");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> S3Profile {
        S3Profile {
            id: "r2".into(),
            endpoint: "https://account.r2.cloudflarestorage.com".into(),
            bucket: "blinko-data".into(),
            region: "auto".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
            upload_prefix: String::new(),
            r2: true,
            ..Default::default()
        }
    }

    // Each assertion pins the *reason*, not merely that it failed: operators act on
    // the message, and a generic "invalid configuration" is what made this
    // undiagnosable in production.
    #[test]
    fn accepts_a_well_formed_profile() {
        profile()
            .validate()
            .expect("baseline profile must be valid");
    }

    #[test]
    fn rejects_underscore_in_bucket_and_says_so() {
        let mut p = profile();
        p.bucket = "blinko_data".into();
        let error = p.validate().expect_err("underscore is not allowed");
        assert!(
            error.to_string().contains("underscores are rejected"),
            "unexpected message: {error}"
        );
    }

    #[test]
    fn rejects_endpoint_with_a_path() {
        let mut p = profile();
        p.endpoint = "https://account.r2.cloudflarestorage.com/blinko".into();
        let error = p.validate().expect_err("path is not allowed");
        assert!(error.to_string().contains("no path"), "got: {error}");
    }

    #[test]
    fn rejects_plain_http_for_remote_hosts() {
        let mut p = profile();
        p.endpoint = "http://example.com".into();
        let error = p.validate().expect_err("http is only for localhost");
        assert!(error.to_string().contains("https"), "got: {error}");
    }

    #[test]
    fn accepts_http_for_localhost() {
        let mut p = profile();
        p.endpoint = "http://127.0.0.1:9000".into();
        p.validate()
            .expect("localhost http must be allowed for MinIO");
    }

    #[test]
    fn names_the_empty_region_with_the_r2_hint() {
        let mut p = profile();
        p.region = String::new();
        let error = p.validate().expect_err("region is required");
        assert!(error.to_string().contains("auto"), "got: {error}");
    }

    #[test]
    fn rejects_reserved_local_id() {
        let mut p = profile();
        p.id = "local".into();
        let error = p.validate().expect_err("local is reserved");
        assert!(error.to_string().contains("reserved"), "got: {error}");
    }

    #[test]
    fn rejects_reserved_upload_prefix() {
        let mut p = profile();
        p.upload_prefix = ".blinko-staging/x".into();
        let error = p.validate().expect_err("staging prefix is reserved");
        assert!(
            error.to_string().contains(".blinko-staging"),
            "got: {error}"
        );
    }

    #[test]
    fn missing_credentials_are_named() {
        let mut p = profile();
        p.secret_access_key = String::new();
        let error = p.validate().expect_err("secret is required");
        assert!(
            error.to_string().contains("secret_access_key"),
            "got: {error}"
        );
    }
}
