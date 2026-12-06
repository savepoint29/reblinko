//! Catalog object inventory: read-only database and streamed storage reads.
use crate::{Result, connect};
use blinko_core::ports::storage::{ObjectStorage, StorageLocation};
use blinko_infra::storage::{LocalStorage, S3Profile};
use futures_util::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};
#[derive(Serialize)]
struct Object {
    attachment_id: i32,
    path: String,
    key: String,
    profile: Option<String>,
    size: u64,
    sha256: Option<String>,
    missing_folder_marker: bool,
}
#[derive(Serialize)]
struct Inventory {
    format: &'static str,
    registered_catalog_only: bool,
    ordinary_missing_objects_verified: bool,
    storage_identities: BTreeMap<String, String>,
    objects: Vec<Object>,
}
pub async fn run(output: &Path) -> Result<()> {
    let pool = connect("BLINKO_MIGRATION_SOURCE_DATABASE_URL").await?;
    let raw = std::env::var("BLINKO_MIGRATION_STORAGE_PROFILES").unwrap_or_else(|_| "[]".into());
    if raw.len() > 65536 {
        return Err("profile configuration exceeds limit".into());
    }
    let profiles: Vec<S3Profile> =
        serde_json::from_str(&raw).map_err(|_| "invalid inventory profiles")?;
    let mut stores: BTreeMap<String, Arc<dyn ObjectStorage>> = BTreeMap::new();
    let mut identities = BTreeMap::new();
    for profile in profiles {
        let identity = profile.identity()?;
        if identities.insert(profile.id.clone(), identity).is_some() {
            return Err("duplicate inventory profile".into());
        }
        stores.insert(
            profile.id.clone(),
            Arc::new(profile.build(4 * 1024 * 1024 * 1024)?),
        );
    }
    let local = std::env::var("BLINKO_MIGRATION_LOCAL_ROOT")
        .ok()
        .map(|root| LocalStorage::new(root, 4 * 1024 * 1024 * 1024));
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments")
        .fetch_one(&mut *tx)
        .await?;
    if count > 100_000 {
        return Err("catalog inventory exceeds limit".into());
    }
    let rows: Vec<(i32, String, String, String)> =
        sqlx::query_as("SELECT id,path,type,size::text FROM attachments ORDER BY id")
            .fetch_all(&mut *tx)
            .await?;
    let mut objects = Vec::new();
    for (id, path, kind, expected) in rows {
        let location = StorageLocation::parse(&path)?;
        let storage: &dyn ObjectStorage = match location.profile() {
            Some(id) => stores
                .get(id)
                .ok_or("configure every remote inventory profile")?
                .as_ref(),
            None => local.as_ref().ok_or("configure inventory local root")?,
        };
        let marker = kind == "folder" && location.key().as_str().ends_with("/.folder");
        let mut size = 0u64;
        let mut hash = Sha256::new();
        let missing = match storage.get(location.key()).await {
            Ok(mut object) => {
                while let Some(chunk) =
                    tokio::time::timeout(Duration::from_secs(60), object.body.next())
                        .await
                        .map_err(|_| "inventory stream timeout")?
                {
                    let chunk = chunk?;
                    size = size
                        .checked_add(chunk.len() as u64)
                        .ok_or("size overflow")?;
                    if size > 4 * 1024 * 1024 * 1024 {
                        return Err("inventory object exceeds limit".into());
                    }
                    hash.update(chunk);
                }
                false
            }
            Err(blinko_core::AppError::NotFound(_)) if marker => true,
            Err(_) => {
                return Err("ordinary object missing or unreadable; inventory rejected".into());
            }
        };
        // Decimal catalog values must describe integer byte lengths exactly.
        let normalized = expected.trim_end_matches('0').trim_end_matches('.');
        let expected = if expected.contains('.') {
            if normalized.is_empty() {
                "0"
            } else {
                normalized
            }
        } else {
            &expected
        };
        if expected
            .parse::<u64>()
            .map_err(|_| "invalid catalog byte size")?
            != size
        {
            return Err("object byte size differs from catalog".into());
        }
        objects.push(Object {
            attachment_id: id,
            path,
            key: location.key().to_string(),
            profile: location.profile().map(str::to_owned),
            size,
            sha256: (!missing).then(|| hex::encode(hash.finalize())),
            missing_folder_marker: missing,
        });
    }
    tx.commit().await?;
    let inventory = Inventory {
        format: "blinko-catalog-objects-v1",
        registered_catalog_only: true,
        ordinary_missing_objects_verified: true,
        storage_identities: identities,
        objects,
    };
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(output).await?;
    use tokio::io::AsyncWriteExt;
    file.write_all(&serde_json::to_vec_pretty(&inventory)?)
        .await?;
    file.sync_all().await?;
    println!(
        "Read-only catalog inventory verified: {} attachments; unrelated bucket keys require a separate full inventory",
        inventory.objects.len()
    );
    Ok(())
}
