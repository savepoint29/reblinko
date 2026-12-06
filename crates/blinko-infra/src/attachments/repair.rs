//! Offline, repeatable reconstruction of genuine zero-byte folder sentinels.
use super::repository::db_error;
use crate::maintenance::Maintenance;
use blinko_core::{AppError, AppResult, ports::storage::ObjectStorage};
use sqlx::{FromRow, PgPool};
#[derive(Debug, Default)]
pub struct MarkerRepair {
    pub checked: usize,
    pub missing: usize,
    pub pending: usize,
}
#[derive(FromRow)]
struct Marker {
    id: i32,
    path: String,
    storage_state: String,
}
pub async fn repair_folder_markers(
    pool: &PgPool,
    storage: &dyn ObjectStorage,
    dry_run: bool,
) -> AppResult<MarkerRepair> {
    let gate = Maintenance::new(pool);
    let _guard = gate.exclusive().await?;
    let snapshot = storage.snapshot().await?;
    let storage = snapshot.as_deref().unwrap_or(storage);
    let mut tx = pool.begin().await.map_err(db_error)?;
    let rows=sqlx::query_as::<_,Marker>(r#"SELECT id,path,"storageState" AS storage_state FROM attachments WHERE type='folder' AND name='.folder' AND size=0 AND "storageState" IN ('ready','pending') ORDER BY id FOR UPDATE"#).fetch_all(&mut *tx).await.map_err(db_error)?;
    let mut candidates = Vec::new();
    let mut report = MarkerRepair::default();
    // Validate every path and existing object before the first repair mutation.
    for row in rows {
        let key = storage.key_for_path(&row.path)?;
        if !key.as_str().ends_with("/.folder") {
            return Err(AppError::InvalidInput("invalid folder marker path".into()));
        }
        let missing = !storage.exists(&key).await?;
        if !missing && storage.metadata(&key).await?.size != 0 {
            return Err(AppError::InvalidInput(
                "nonempty folder marker must not be overwritten".into(),
            ));
        }
        report.checked += 1;
        report.missing += usize::from(missing);
        report.pending += usize::from(row.storage_state == "pending");
        candidates.push((row, key, missing));
    }
    if !dry_run {
        for (row, key, missing) in candidates {
            if missing {
                storage.ensure_empty_marker(&key).await?;
            }
            if row.storage_state == "pending" {
                sqlx::query(r#"UPDATE attachments SET "storageState"='ready',"storageError"=NULL,"updatedAt"=now() WHERE id=$1"#).bind(row.id).execute(&mut *tx).await.map_err(db_error)?;
            }
        }
    }
    tx.commit().await.map_err(db_error)?;
    Ok(report)
}
