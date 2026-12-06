//! Durable local file relocation. A pending intent fences catalog writes and backups.
use super::{PostgresAttachmentRepository, repository::db_error};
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
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(FromRow)]
struct Intent {
    id: Uuid,
    attachment_id: i32,
    account_id: i32,
    source_path: String,
    target_path: String,
    target_name: String,
    target_prefix: String,
    target_depth: Option<i32>,
    sha256: String,
    size: i64,
}
async fn fingerprint(storage: &dyn ObjectStorage, key: &StorageKey) -> AppResult<(String, i64)> {
    let mut object = storage.get(key).await?;
    let mut hash = Sha256::new();
    let mut size = 0_i64;
    while let Some(chunk) = object.body.next().await {
        let chunk = chunk?;
        size = size
            .checked_add(
                i64::try_from(chunk.len())
                    .map_err(|_| AppError::InvalidInput("file size overflow".into()))?,
            )
            .ok_or_else(|| AppError::InvalidInput("file size overflow".into()))?;
        hash.update(chunk);
    }
    Ok((hex::encode(hash.finalize()), size))
}

pub(super) async fn relocate(
    repo: &PostgresAttachmentRepository,
    pool: &PgPool,
    account: i64,
    attachment: i64,
    update: &AttachmentLocationUpdate,
    storage: &dyn ObjectStorage,
) -> AppResult<Option<Attachment>> {
    let Some(current) = repo.find_owned(account, attachment).await? else {
        return Ok(None);
    };
    if current.path == update.path {
        return Ok(Some(current));
    }
    let source = storage.key_for_path(&current.path)?;
    let target = storage.key_for_path(&update.path)?;
    let mut tx = pool.begin().await.map_err(db_error)?;
    let mut paths = [&current.path, &update.path];
    paths.sort();
    for path in paths {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,8585))")
            .bind(path)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
    }
    // Serialize intent creation with delete/association and other relocation requests.
    sqlx::query("SELECT id FROM attachments WHERE id=$1 FOR UPDATE")
        .bind(
            i32::try_from(attachment)
                .map_err(|_| AppError::InvalidInput("attachment id overflow".into()))?,
        )
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    let existing: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id,target_path FROM file_operations WHERE attachment_id=$1 AND state='pending'",
    )
    .bind(attachment as i32)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?;
    let id = if let Some((id, path)) = existing {
        if path != update.path {
            return Err(AppError::InvalidInput(
                "recover the pending relocation before changing its destination".into(),
            ));
        }
        id
    } else {
        let still_ready: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE id=$1 AND path=$2 AND \"storageState\"='ready')").bind(attachment as i32).bind(&current.path).fetch_one(&mut *tx).await.map_err(db_error)?;
        if !still_ready {
            return Err(AppError::InvalidInput(
                "attachment changed during relocation".into(),
            ));
        }
        let collision: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE path=$1) OR EXISTS(SELECT 1 FROM file_operations WHERE source_path=$1 AND state='completed' AND attachment_id<>$2)")
                .bind(&update.path)
                .bind(attachment as i32)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
        if collision || storage.exists(&target).await? {
            return Err(AppError::InvalidInput(
                "relocation destination already exists".into(),
            ));
        }
        let shared: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE path=$1 AND id<>$2)")
                .bind(&current.path)
                .bind(attachment as i32)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
        if shared {
            return Err(AppError::InvalidInput("multiple attachment records share the source path; repair catalog ownership before moving".into()));
        }
        let (hash, size) = fingerprint(storage, &source).await?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO file_operations(id,attachment_id,account_id,source_path,target_path,target_name,target_prefix,target_depth,sha256,size) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(id).bind(attachment as i32).bind(i32::try_from(account).map_err(|_| AppError::InvalidInput("account id overflow".into()))?).bind(&current.path).bind(&update.path).bind(&update.name).bind(&update.prefix_path).bind(update.depth).bind(hash).bind(size).execute(&mut *tx).await.map_err(db_error)?;
        id
    };
    tx.commit().await.map_err(db_error)?;
    finish(pool, storage, id).await?;
    repo.find_owned(account, attachment).await
}

async fn finish(pool: &PgPool, storage: &dyn ObjectStorage, id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await.map_err(db_error)?;
    let intent: Option<Intent> =
        sqlx::query_as("SELECT * FROM file_operations WHERE id=$1 AND state='pending' FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;
    let Some(intent) = intent else { return Ok(()) };
    sqlx::query("SELECT id FROM attachments WHERE id=$1 FOR UPDATE")
        .bind(intent.attachment_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    let source = storage.key_for_path(&intent.source_path)?;
    let target = storage.key_for_path(&intent.target_path)?;
    let expected = (intent.sha256.clone(), intent.size);
    let source_exists = storage.exists(&source).await?;
    let target_exists = storage.exists(&target).await?;
    if source_exists {
        if fingerprint(storage, &source).await? != expected {
            return Err(AppError::InvalidInput(
                "relocation source checksum changed; manual repair required".into(),
            ));
        }
        if target_exists {
            if fingerprint(storage, &target).await? != expected {
                return Err(AppError::InvalidInput(
                    "relocation destination checksum mismatch; manual repair required".into(),
                ));
            }
            // Verified copy publication interrupted before source removal.
            storage.delete(&source).await?;
        } else {
            storage.move_object(&source, &target).await?;
        }
    }
    if !storage.exists(&target).await? || fingerprint(storage, &target).await? != expected {
        return Err(AppError::InvalidInput(
            "relocation bytes missing or changed; restore the recorded file before recovery".into(),
        ));
    }
    // Mark completed in this same transaction so the mutation guard permits publication.
    sqlx::query("UPDATE file_operations SET state='completed',completed_at=now() WHERE id=$1")
        .bind(intent.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    let result=sqlx::query("UPDATE attachments SET name=$3,path=$4,\"perfixPath\"=$5,depth=$6,\"updatedAt\"=now() WHERE id=$1 AND path=$2 AND \"storageState\"='ready' AND (\"accountId\"=$7 OR \"noteId\" IN (SELECT id FROM notes WHERE \"accountId\"=$7))")
        .bind(intent.attachment_id).bind(&intent.source_path).bind(intent.target_name).bind(intent.target_path).bind(intent.target_prefix).bind(intent.target_depth).bind(intent.account_id).execute(&mut *tx).await.map_err(db_error)?;
    if result.rows_affected() != 1 {
        return Err(AppError::InvalidInput(
            "relocation catalog changed; manual repair required".into(),
        ));
    }
    tx.commit().await.map_err(db_error)?;
    Ok(())
}

/// Stop writers before invoking this offline entrypoint; it also obtains the maintenance barrier.
pub async fn recover(
    pool: &PgPool,
    storage: &dyn ObjectStorage,
    dry_run: bool,
) -> AppResult<usize> {
    // Fast path before touching the exclusive barrier.
    //
    // This runs on every start, and an exclusive barrier makes every *other*
    // instance's startup fail immediately: `Maintenance::shared` uses
    // `pg_try_advisory_xact_lock_shared`, which does not wait, so siblings exit with
    // "writes are paused for maintenance". On a platform that cold-starts several
    // instances at once that is fatal - observed as one instance serving while four
    // others died within four seconds. A healthy instance has nothing to recover, so
    // check that first and skip the lock (and the storage snapshot) entirely.
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM file_operations WHERE state='pending'")
            .fetch_one(pool)
            .await
            .map_err(db_error)?;
    if pending == 0 {
        return Ok(0);
    }

    let maintenance = crate::maintenance::Maintenance::new(pool);
    let _guard = maintenance.exclusive().await?;
    let snapshot = storage.snapshot().await?;
    let storage = snapshot.as_deref().unwrap_or(storage);
    // Re-read under the barrier: the count above may be stale.
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM file_operations WHERE state='pending' ORDER BY created_at,id",
    )
    .fetch_all(pool)
    .await
    .map_err(db_error)?;
    if !dry_run {
        for id in &ids {
            finish(pool, storage, *id).await?;
        }
    }
    Ok(ids.len())
}
