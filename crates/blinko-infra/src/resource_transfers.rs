//! Profile-pinned transfer plans in durable jobs; bytes and aliases use file_operations.
//! Enqueue never issues a relocation intent: startup/offline journal recovery must
//! not execute queued work before current worker authorization. Once authorized,
//! an issued journal remains recoverable even if byte movement was interrupted.
use crate::{
    attachments::PostgresAttachmentRepository,
    jobs::{ClaimedJob, enqueue_job},
    worker::{JobHandler, JobHandlerRegistry},
};
use async_trait::async_trait;
use blinko_contract::jobs::JobSpec;
use blinko_core::{
    AppError, AppResult,
    domain::attachment::AttachmentLocationUpdate,
    ports::{
        attachments::AttachmentRepository,
        storage::{ObjectStorage, StorageKey, StorageLocation, validate_profile},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

pub const TRANSFER_JOB: &str = "attachment.profile_transfer";
fn db(_: sqlx::Error) -> AppError {
    AppError::unavailable("resource transfer", "database operation failed")
}
fn pg_id(id: i64) -> AppResult<i32> {
    i32::try_from(id).map_err(|_| invalid("id overflow"))
}
fn invalid(message: &str) -> AppError {
    AppError::InvalidInput(message.into())
}
#[derive(Clone, Serialize, Deserialize)]
pub struct TransferItem {
    pub attachment_id: i64,
    pub source_path: String,
    pub target_path: String,
    pub bytes: u64,
    pub references: i64,
    pub source_note_ids: Vec<i32>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct TransferPlan {
    pub owner: i64,
    pub auth_version: i64,
    pub target_profile: String,
    pub target_identity: String,
    pub resources: usize,
    pub bytes: u64,
    pub references: i64,
    pub items: Vec<TransferItem>,
    #[serde(default)]
    pub completed: Vec<i64>,
}

async fn target(pool: &PgPool, profile: &str) -> AppResult<(String, String)> {
    validate_profile(profile)?;
    if profile == "local" {
        return Ok(("local".into(), String::new()));
    }
    let profiles = crate::storage::load_profiles(pool).await?;
    let p = profiles
        .iter()
        .find(|p| p.id == profile)
        .ok_or_else(|| invalid("target storage profile unavailable"))?;
    Ok((p.identity()?, p.upload_prefix.clone()))
}

// Every execution uses authoritative ownership and current note state. A resource
// attached to another owner's note is deliberately excluded from this helper.
async fn admin_version(pool: &PgPool, owner: i64) -> AppResult<i64> {
    sqlx::query_scalar("SELECT \"authVersion\" FROM accounts WHERE id=$1 AND role='superadmin'")
        .bind(pg_id(owner)?)
        .fetch_optional(pool)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::Forbidden("current administrator role required".into()))
}
async fn authorize(pool: &PgPool, owner: i64, id: i64) -> AppResult<Vec<i32>> {
    let result: Option<(Vec<i32>, bool)> = sqlx::query_as(r#"
      SELECT ARRAY(SELECT n.id FROM notes n WHERE n.id=a."noteId" OR EXISTS
        (SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id) ORDER BY n.id),
        NOT EXISTS(SELECT 1 FROM notes n WHERE
          (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id))
          AND (n."accountId"<>$2 OR COALESCE(n."isRecycle",false)))
      FROM attachments a WHERE a.id=$1 AND a."storageState"='ready'
        AND EXISTS(SELECT 1 FROM accounts WHERE id=$2)
        AND (a."accountId"=$2 OR EXISTS(SELECT 1 FROM notes n WHERE n."accountId"=$2 AND
          (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id))))
    "#).bind(pg_id(id)?).bind(pg_id(owner)?).fetch_optional(pool).await.map_err(db)?;
    match result {
        Some((refs, true)) => Ok(refs),
        _ => Err(AppError::Forbidden(
            "resource ownership or current note state does not permit transfer".into(),
        )),
    }
}

/// Read-only preflight. Destinations are fixed in the subsequently queued plan.
pub async fn preview(
    pool: &PgPool,
    storage: &dyn ObjectStorage,
    owner: i64,
    ids: &[i64],
    profile: &str,
) -> AppResult<TransferPlan> {
    if ids.is_empty() || ids.len() > 100 || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(invalid("select 1–100 distinct resources"));
    }
    let auth_version = admin_version(pool, owner).await?;
    let (identity, prefix) = target(pool, profile).await?;
    let repo = PostgresAttachmentRepository::new(pool.clone());
    let mut plan = TransferPlan {
        owner,
        auth_version,
        target_profile: profile.into(),
        target_identity: identity,
        resources: 0,
        bytes: 0,
        references: 0,
        items: vec![],
        completed: vec![],
    };
    for id in ids {
        let note_ids = authorize(pool, owner, *id).await?;
        let refs = note_ids.len() as i64;
        let a = repo
            .find_owned(owner, *id)
            .await?
            .ok_or_else(|| invalid("resource unavailable"))?;
        let location = StorageLocation::parse(&a.path)?;
        if location.profile().unwrap_or("local") == profile {
            return Err(invalid("resource already uses target profile"));
        }
        let key = storage.key_for_path(&a.path)?;
        let bytes = storage.metadata(&key).await?.size;
        // Random namespace prevents collision with names, prefixes and prior aliases.
        // Preserve catalog name/folder separately; only physical location changes.
        let physical = StorageKey::parse(format!(
            "{}resource-transfers/{}/{}",
            if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}/")
            },
            Uuid::new_v4(),
            id
        ))?;
        let path = if profile == "local" {
            format!("/api/file/{physical}")
        } else {
            format!("/api/storage/{profile}/{physical}")
        };
        plan.bytes = plan
            .bytes
            .checked_add(bytes)
            .ok_or_else(|| invalid("transfer size overflow"))?;
        plan.references += refs;
        plan.items.push(TransferItem {
            attachment_id: *id,
            source_path: a.path,
            target_path: path,
            bytes,
            references: refs,
            source_note_ids: note_ids,
        });
    }
    plan.resources = plan.items.len();
    Ok(plan)
}

pub async fn enqueue(
    pool: &PgPool,
    storage: &dyn ObjectStorage,
    owner: i64,
    ids: &[i64],
    profile: &str,
    confirm: bool,
    authenticated_version: i64,
) -> AppResult<i64> {
    if !confirm {
        return Err(invalid("explicit transfer confirmation required"));
    }
    let plan = preview(pool, storage, owner, ids, profile).await?;
    if plan.auth_version != authenticated_version {
        return Err(AppError::Unauthorized(
            "credentials changed; authenticate again".into(),
        ));
    }
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    let id = enqueue_job(
        &mut tx,
        &JobSpec::new(
            TRANSFER_JOB,
            serde_json::to_value(plan).map_err(|_| invalid("invalid transfer plan"))?,
        ),
    )
    .await?;
    tx.commit().await.map_err(db)?;
    Ok(id)
}

pub async fn status(pool: &PgPool, owner: i64, id: i64) -> AppResult<Value> {
    admin_version(pool, owner).await?;
    let row: Option<(String,i32,i32,Value)> =sqlx::query_as("SELECT state,attempts,max_attempts,payload FROM jobs WHERE id=$1 AND kind=$2 AND payload->>'owner'=$3")
        .bind(id).bind(TRANSFER_JOB).bind(owner.to_string()).fetch_optional(pool).await.map_err(db)?;
    let (state, attempts, max_attempts, payload) =
        row.ok_or_else(|| invalid("transfer not found"))?;
    Ok(
        json!({"id":id,"state":state,"attempts":attempts,"max_attempts":max_attempts,"plan":payload}),
    )
}

pub struct TransferHandler {
    pool: PgPool,
    storage: Arc<dyn ObjectStorage>,
}
impl TransferHandler {
    pub fn new(pool: PgPool, storage: Arc<dyn ObjectStorage>) -> Self {
        Self { pool, storage }
    }
}
#[async_trait]
impl JobHandler for TransferHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        if job.payload_version != 1 {
            return Err(invalid("unsupported transfer payload version"));
        }
        let mut plan: TransferPlan = serde_json::from_value(job.payload.clone())
            .map_err(|_| invalid("invalid transfer payload"))?;
        if target(&self.pool, &plan.target_profile).await?.0 != plan.target_identity {
            return Err(invalid("transfer target identity changed"));
        }
        let storage = self
            .storage
            .snapshot()
            .await?
            .unwrap_or_else(|| self.storage.clone());
        let repo = PostgresAttachmentRepository::new(self.pool.clone());
        for item in &plan.items {
            if plan.completed.contains(&item.attachment_id) {
                continue;
            }
            if admin_version(&self.pool, plan.owner).await? != plan.auth_version {
                return Err(AppError::Forbidden(
                    "queued transfer authorization revoked".into(),
                ));
            }
            if authorize(&self.pool, plan.owner, item.attachment_id).await? != item.source_note_ids
            {
                return Err(AppError::Forbidden(
                    "resource note associations changed after enqueue".into(),
                ));
            }
            let a = repo
                .find_owned(plan.owner, item.attachment_id)
                .await?
                .ok_or_else(|| invalid("resource unavailable"))?;
            if a.path != item.target_path {
                if a.path != item.source_path {
                    return Err(invalid(
                        "resource location changed after transfer was queued",
                    ));
                }
                let update = AttachmentLocationUpdate {
                    path: item.target_path.clone(),
                    name: a.name,
                    prefix_path: a.prefix_path.unwrap_or_default(),
                    depth: a.depth,
                };
                repo.relocate_owned(plan.owner, item.attachment_id, &update, storage.as_ref())
                    .await?
                    .ok_or_else(|| invalid("resource ownership changed"))?;
            } else {
                // Retry after publication but before progress checkpoint. Only our
                // completed journal proves this is this operation's destination.
                let published:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM file_operations WHERE attachment_id=$1 AND account_id=$2 AND source_path=$3 AND target_path=$4 AND state='completed')")
                    .bind(pg_id(item.attachment_id)?).bind(pg_id(plan.owner)?).bind(&item.source_path).bind(&item.target_path).fetch_one(&self.pool).await.map_err(db)?;
                if !published {
                    return Err(invalid("transfer destination has no completed journal"));
                }
            }
            plan.completed.push(item.attachment_id);
            let progress =
                serde_json::to_value(&plan).map_err(|_| invalid("invalid transfer progress"))?;
            let result=sqlx::query("UPDATE jobs SET payload=$4,updated_at=now() WHERE id=$1 AND state='running' AND lock_token=$2 AND lease_generation=$3 AND lease_expires_at>now()")
                .bind(job.id).bind(job.lock_token).bind(job.lease_generation).bind(progress).execute(&self.pool).await.map_err(db)?;
            if result.rows_affected() != 1 {
                return Err(AppError::unavailable(
                    "resource transfer",
                    "job lease expired",
                ));
            }
        }
        Ok(())
    }
}
pub fn register(
    registry: &mut JobHandlerRegistry,
    pool: PgPool,
    storage: Arc<dyn ObjectStorage>,
) -> AppResult<()> {
    registry.register(TRANSFER_JOB, Arc::new(TransferHandler::new(pool, storage)))
}

/// Explicitly reauthorize an exhausted transfer without changing any destinations.
pub async fn retry(
    pool: &PgPool,
    owner: i64,
    id: i64,
    version: i64,
    confirm: bool,
) -> AppResult<()> {
    if !confirm {
        return Err(invalid("explicit transfer retry confirmation required"));
    }
    if admin_version(pool, owner).await? != version {
        return Err(AppError::Unauthorized("credentials changed".into()));
    }
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    let payload:Option<Value>=sqlx::query_scalar("SELECT payload FROM jobs WHERE id=$1 AND kind=$2 AND state='dead' AND payload->>'owner'=$3 FOR UPDATE")
        .bind(id).bind(TRANSFER_JOB).bind(owner.to_string()).fetch_optional(&mut *tx).await.map_err(db)?;
    let mut plan: TransferPlan = serde_json::from_value(
        payload.ok_or_else(|| invalid("only exhausted transfers can be retried"))?,
    )
    .map_err(|_| invalid("invalid transfer plan"))?;
    if target(pool, &plan.target_profile).await?.0 != plan.target_identity {
        return Err(invalid("transfer target identity changed"));
    }
    for item in &plan.items {
        if !plan.completed.contains(&item.attachment_id)
            && authorize(pool, owner, item.attachment_id).await? != item.source_note_ids
        {
            return Err(AppError::Forbidden(
                "resource note associations changed".into(),
            ));
        }
    }
    plan.auth_version = version;
    sqlx::query("UPDATE jobs SET payload=$2,state='pending',attempts=0,available_at=now(),lock_token=NULL,lease_expires_at=NULL,updated_at=now() WHERE id=$1")
        .bind(id).bind(serde_json::to_value(plan).map_err(|_|invalid("invalid transfer plan"))?).execute(&mut *tx).await.map_err(db)?;
    tx.commit().await.map_err(db)
}
