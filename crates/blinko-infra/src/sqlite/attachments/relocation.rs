//! Persist the intent before touching bytes; publish only after fingerprint verification.
use super::{SqliteAttachmentRepository, repository::db_error};
use blinko_core::{
    AppError, AppResult,
    domain::attachment::{Attachment, AttachmentLocationUpdate},
    ports::{
        attachments::AttachmentRepository,
        storage::{ObjectStorage, StorageKey},
    },
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
#[derive(FromRow)]
struct Intent {
    id: String,
    attachment_id: i64,
    account_id: i64,
    source_path: String,
    target_path: String,
    target_name: String,
    target_prefix: Option<String>,
    target_depth: Option<i32>,
    sha256: String,
    size: i64,
}
async fn fingerprint(storage: &dyn ObjectStorage, key: &StorageKey) -> AppResult<(String, i64)> {
    let mut object = storage.get(key).await?;
    let mut hash = Sha256::new();
    let mut size = 0i64;
    while let Some(chunk) = object.body.next().await {
        let chunk = chunk?;
        size = size
            .checked_add(chunk.len() as i64)
            .ok_or_else(|| AppError::InvalidInput("file size overflow".into()))?;
        hash.update(chunk);
    }
    Ok((hex::encode(hash.finalize()), size))
}
pub(super) async fn relocate(
    repo: &SqliteAttachmentRepository,
    pool: &SqlitePool,
    account: i64,
    attachment: i64,
    update: &AttachmentLocationUpdate,
    storage: &dyn ObjectStorage,
) -> AppResult<Option<Attachment>> {
    let snapshot = storage.snapshot().await?;
    let storage = snapshot.as_deref().unwrap_or(storage);
    let Some(current) = repo.find_owned(account, attachment).await? else {
        return Ok(None);
    };
    if current.path == update.path {
        return Ok(Some(current));
    }
    let source = storage.key_for_path(&current.path)?;
    let target = storage.key_for_path(&update.path)?;
    let existing: Option<(String, String)> = sqlx::query_as(
        "SELECT id,target_path FROM file_operations WHERE attachment_id=?1 AND state='pending'",
    )
    .bind(attachment)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?;
    let id = if let Some((id, path)) = existing {
        if path != update.path {
            return Err(AppError::InvalidInput(
                "recover pending relocation before changing destination".into(),
            ));
        }
        id
    } else {
        // Storage IO never holds the SQLite writer lock. Recheck all catalog predicates afterwards.
        if storage.exists(&target).await? {
            return Err(AppError::InvalidInput(
                "relocation destination already exists".into(),
            ));
        }
        let (hash, size) = fingerprint(storage, &source).await?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE id=?1 AND path=?2 AND \"storageState\"='ready') AND NOT EXISTS(SELECT 1 FROM attachments WHERE path IN (?2,?3) AND id<>?1) AND NOT EXISTS(SELECT 1 FROM file_operations WHERE state='pending' AND (source_path IN (?2,?3) OR target_path IN (?2,?3))) AND NOT EXISTS(SELECT 1 FROM file_operations WHERE state='completed' AND source_path=?3 AND attachment_id<>?1)").bind(attachment).bind(&current.path).bind(&update.path).fetch_one(&mut *tx).await.map_err(db_error)?;
        if !valid {
            return Err(AppError::InvalidInput(
                "relocation catalog changed or destination reserved".into(),
            ));
        }
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO file_operations(id,attachment_id,account_id,source_path,target_path,target_name,target_prefix,target_depth,sha256,size) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)").bind(&id).bind(attachment).bind(account).bind(&current.path).bind(&update.path).bind(&update.name).bind(&update.prefix_path).bind(update.depth).bind(hash).bind(size).execute(&mut *tx).await.map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        id
    };
    finish(pool, storage, &id).await?;
    repo.find_owned(account, attachment).await
}
async fn finish(pool: &SqlitePool, storage: &dyn ObjectStorage, id: &str) -> AppResult<()> {
    let intent: Option<Intent> =
        sqlx::query_as("SELECT * FROM file_operations WHERE id=?1 AND state='pending'")
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
    let Some(i) = intent else { return Ok(()) };
    let source = storage.key_for_path(&i.source_path)?;
    let target = storage.key_for_path(&i.target_path)?;
    let expected = (i.sha256.clone(), i.size);
    if storage.exists(&source).await? {
        if fingerprint(storage, &source).await? != expected {
            return Err(AppError::InvalidInput(
                "relocation source checksum changed".into(),
            ));
        }
        if storage.exists(&target).await? {
            if fingerprint(storage, &target).await? != expected {
                return Err(AppError::InvalidInput(
                    "relocation destination checksum mismatch".into(),
                ));
            }
            storage.delete(&source).await?;
        } else {
            storage.move_object(&source, &target).await?;
        }
    }
    if !storage.exists(&target).await? || fingerprint(storage, &target).await? != expected {
        return Err(AppError::InvalidInput(
            "relocation bytes missing or changed".into(),
        ));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
    let changed=sqlx::query("UPDATE file_operations SET state='completed',completed_at=(CAST(strftime('%s','now') AS INTEGER)*1000) WHERE id=?1 AND state='pending'").bind(&i.id).execute(&mut *tx).await.map_err(db_error)?.rows_affected();
    if changed == 0 {
        tx.commit().await.map_err(db_error)?;
        return Ok(());
    }
    let changed=sqlx::query("UPDATE attachments SET name=?3,path=?4,\"perfixPath\"=?5,depth=?6,\"updatedAt\"=(CAST(strftime('%s','now') AS INTEGER)*1000) WHERE id=?1 AND path=?2 AND \"storageState\"='ready' AND (\"accountId\"=?7 OR EXISTS(SELECT 1 FROM notes n WHERE n.\"accountId\"=?7 AND (n.id=attachments.\"noteId\" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=attachments.id))))").bind(i.attachment_id).bind(i.source_path).bind(i.target_name).bind(i.target_path).bind(i.target_prefix).bind(i.target_depth).bind(i.account_id).execute(&mut *tx).await.map_err(db_error)?.rows_affected();
    if changed != 1 {
        return Err(AppError::InvalidInput("relocation catalog changed".into()));
    }
    tx.commit().await.map_err(db_error)?;
    Ok(())
}
/// Call under the application's exclusive maintenance barrier during startup recovery.
pub async fn recover(
    pool: &SqlitePool,
    storage: &dyn ObjectStorage,
    dry_run: bool,
) -> AppResult<usize> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM file_operations WHERE state='pending' ORDER BY created_at,id",
    )
    .fetch_all(pool)
    .await
    .map_err(db_error)?;
    let snapshot = storage.snapshot().await?;
    let storage = snapshot.as_deref().unwrap_or(storage);
    if !dry_run {
        for id in &ids {
            finish(pool, storage, id).await?;
        }
    }
    Ok(ids.len())
}
