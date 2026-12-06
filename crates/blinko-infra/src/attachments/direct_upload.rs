//! Durable sessions; snapshots and signed URLs must never be logged.
use crate::{
    jobs::{ClaimedJob, EnqueueOptions, enqueue_job_with_options},
    storage::{S3Profile, direct_upload::DirectUploadStorage, load_profiles},
    worker::JobHandler,
};
use blinko_contract::jobs::JobSpec;
use blinko_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;
pub const CLEANUP_JOB: &str = "attachment.direct_upload_cleanup";
fn db(_: sqlx::Error) -> AppError {
    AppError::unavailable("direct upload", "database operation failed")
}
fn invalid() -> AppError {
    AppError::InvalidInput("invalid direct upload session".into())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Initiate {
    pub name: String,
    pub size: u64,
    pub content_type: String,
    pub note_id: Option<i64>,
    pub profile_id: String,
}
#[derive(Serialize)]
pub struct Grant {
    pub session_id: Uuid,
    pub attachment_id: i32,
    pub upload_url: String,
    pub method: &'static str,
    pub headers: serde_json::Value,
    pub expected_size: u64,
    pub expires_at_millis: i64,
}
#[derive(Serialize)]
pub struct Completed {
    pub attachment_id: i32,
    pub path: String,
}
#[derive(FromRow)]
struct Session {
    attachment_id: i32,
    account_id: i64,
    profile_identity: String,
    profile_snapshot: serde_json::Value,
    stage_key: String,
    final_key: String,
    expected_size: i64,
    content_type: String,
    state: String,
    verified_sha256: Option<String>,
}
fn adapter(s: &Session) -> AppResult<DirectUploadStorage> {
    let p: S3Profile = serde_json::from_value(s.profile_snapshot.clone()).map_err(|_| invalid())?;
    if p.identity()? != s.profile_identity {
        return Err(invalid());
    }
    DirectUploadStorage::new(&p)
}
pub async fn initiate(pool: &PgPool, actor: i64, input: Initiate, limit: u64) -> AppResult<Grant> {
    if input.size > limit.min(100 * 1024 * 1024)
        || input.size > i64::MAX as u64
        || input.name.is_empty()
        || input.name.len() > 255
        || input.name.chars().any(char::is_control)
        || input.name.contains(['/', '\\'])
        || input.content_type.len() > 255
        || !input.content_type.contains('/')
        || input.content_type.bytes().any(|b| b <= 32 || b >= 127)
    {
        return Err(invalid());
    }
    let profile = load_profiles(pool)
        .await?
        .into_iter()
        .find(|p| p.id == input.profile_id && p.direct_upload_enabled)
        .ok_or_else(invalid)?;
    let storage = DirectUploadStorage::new(&profile)?;
    let id = Uuid::new_v4();
    let stage = format!(".blinko-staging/direct/{id}");
    let suffix = format!("uploads/{}", Uuid::new_v4());
    let final_key = if profile.upload_prefix.is_empty() {
        suffix
    } else {
        format!("{}/{suffix}", profile.upload_prefix)
    };
    let path = format!("/api/storage/{}/{final_key}", profile.id);
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    // Lock the account to serialize reservations and cap abandoned sessions.
    let exists: Option<i32> =
        sqlx::query_scalar("SELECT id FROM accounts WHERE id::bigint=$1 FOR UPDATE")
            .bind(actor)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    if exists.is_none() {
        return Err(invalid());
    }
    let pending:i64=sqlx::query_scalar("SELECT count(*) FROM direct_upload_sessions WHERE account_id=$1 AND state IN ('pending','publishing') AND NOT cleanup_done").bind(actor).fetch_one(&mut *tx).await.map_err(db)?;
    if pending >= 10 {
        return Err(AppError::InvalidInput(
            "too many pending direct uploads".into(),
        ));
    }
    if let Some(note) = input.note_id {
        let owned:Option<i32>=sqlx::query_scalar("SELECT id FROM notes WHERE id::bigint=$1 AND \"accountId\"::bigint=$2 AND NOT COALESCE(\"isRecycle\",false) FOR UPDATE").bind(note).bind(actor).fetch_optional(&mut *tx).await.map_err(db)?;
        if owned.is_none() {
            return Err(invalid());
        }
    }
    let aid:i32=sqlx::query_scalar("INSERT INTO attachments (name,path,size,type,\"noteId\",\"accountId\",\"storageState\",\"updatedAt\") VALUES($1,$2,$3::numeric,$4,$5::bigint::integer,$6::bigint::integer,'pending',now()) RETURNING id").bind(&input.name).bind(&path).bind(input.size.to_string()).bind(&input.content_type).bind(input.note_id).bind(actor).fetch_one(&mut *tx).await.map_err(db)?;
    let expires:i64=sqlx::query_scalar("INSERT INTO direct_upload_sessions(id,attachment_id,account_id,profile_id,profile_identity,profile_snapshot,stage_key,final_key,expected_size,content_type,expires_at,cleanup_after) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,now()+interval '5 minutes',now()+interval '15 minutes') RETURNING (extract(epoch FROM expires_at)*1000)::bigint").bind(id).bind(aid).bind(actor).bind(&profile.id).bind(profile.identity()?).bind(serde_json::to_value(&profile).map_err(|_|invalid())?).bind(&stage).bind(&final_key).bind(input.size as i64).bind(&input.content_type).fetch_one(&mut *tx).await.map_err(db)?;
    let jid = enqueue_job_with_options(
        &mut tx,
        &JobSpec::new(CLEANUP_JOB, serde_json::json!({"session_id":id})),
        &EnqueueOptions::idempotent(format!("direct-cleanup:{id}")),
    )
    .await?;
    sqlx::query("UPDATE jobs SET available_at=now()+interval '15 minutes' WHERE id=$1")
        .bind(jid)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    // Commit reservation before issuing a capability. Signing failures remain cleanup eligible.
    tx.commit().await.map_err(db)?;
    let url = storage
        .sign(&stage, id, input.size, &input.content_type)
        .await?;
    Ok(Grant {
        session_id: id,
        attachment_id: aid,
        upload_url: url,
        method: "PUT",
        headers: serde_json::json!({"Content-Type":input.content_type,"If-None-Match":"*","x-amz-meta-blinko-session":id}),
        expected_size: input.size,
        expires_at_millis: expires,
    })
}
pub async fn complete(pool: &PgPool, actor: i64, id: Uuid) -> AppResult<Completed> {
    // Session lock serializes abort/complete/cleanup. Publication is create-only; the
    // signed immutable stage's session metatag survives the copy for crash recovery.
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    let s: Session = sqlx::query_as(
        "SELECT * FROM direct_upload_sessions WHERE id=$1 AND account_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or_else(invalid)?;
    let live: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id::bigint=$1)")
            .bind(actor)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    if !live {
        return Err(invalid());
    }
    let note: Option<i32> = sqlx::query_scalar(
        "SELECT \"noteId\" FROM attachments WHERE id=$1 AND \"accountId\"::bigint=$2 FOR UPDATE",
    )
    .bind(s.attachment_id)
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or_else(invalid)?;
    if let Some(note) = note {
        let owned:Option<i32>=sqlx::query_scalar("SELECT id FROM notes WHERE id=$1 AND \"accountId\"::bigint=$2 AND NOT COALESCE(\"isRecycle\",false) FOR UPDATE").bind(note).bind(actor).fetch_optional(&mut *tx).await.map_err(db)?;
        if owned.is_none() {
            return Err(invalid());
        }
    }
    let path:String=sqlx::query_scalar("SELECT path FROM attachments WHERE id=$1 AND \"accountId\"::bigint=$2 AND \"storageState\" IN ('pending','ready') AND (\"noteId\" IS NULL OR EXISTS(SELECT 1 FROM notes WHERE notes.id=attachments.\"noteId\" AND notes.\"accountId\"::bigint=$2)) FOR UPDATE").bind(s.attachment_id).bind(actor).fetch_optional(&mut *tx).await.map_err(db)?.ok_or_else(invalid)?;
    let profile_id = s
        .profile_snapshot
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(invalid)?;
    if s.state == "completed" {
        tx.commit().await.map_err(db)?;
        return Ok(Completed {
            attachment_id: s.attachment_id,
            path,
        });
    }
    if path != format!("/api/storage/{profile_id}/{}", s.final_key) {
        return Err(invalid());
    }
    if !matches!(s.state.as_str(), "pending" | "publishing") {
        return Err(invalid());
    }
    let expired: bool =
        sqlx::query_scalar("SELECT expires_at<=now() FROM direct_upload_sessions WHERE id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    validate_destination(&mut tx, &s).await?;
    let store = adapter(&s)?;
    // Crash after copy may be completed even after expiry; never publish new bytes then.
    let existing = store.exists(&s.final_key).await?;
    if expired && !existing {
        return Err(invalid());
    }
    let fingerprint = store
        .verify(&s.stage_key, id, s.expected_size as u64, &s.content_type)
        .await?;
    if s.verified_sha256
        .as_ref()
        .is_some_and(|v| v != &fingerprint)
    {
        return Err(invalid());
    }
    if !existing {
        store
            .publish(
                &s.stage_key,
                &s.final_key,
                id,
                s.expected_size as u64,
                &s.content_type,
            )
            .await?;
    }
    let final_hash = store
        .verify(&s.final_key, id, s.expected_size as u64, &s.content_type)
        .await?;
    if final_hash != fingerprint {
        return Err(invalid());
    }
    let changed=sqlx::query("UPDATE attachments SET \"storageState\"='ready',\"storageError\"=NULL,\"updatedAt\"=now() WHERE id=$1 AND \"accountId\"::bigint=$2 AND \"storageState\"='pending'").bind(s.attachment_id).bind(actor).execute(&mut *tx).await.map_err(db)?.rows_affected();
    if changed != 1 {
        return Err(invalid());
    }
    if let Some(note) = note {
        sqlx::query("INSERT INTO note_attachments(note_id,attachment_id,sort_order) VALUES($1,$2,0) ON CONFLICT DO NOTHING").bind(note).bind(s.attachment_id).execute(&mut *tx).await.map_err(db)?;
    }
    sqlx::query("UPDATE direct_upload_sessions SET state='completed',verified_sha256=$2,updated_at=now() WHERE id=$1").bind(id).bind(fingerprint).execute(&mut *tx).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(Completed {
        attachment_id: s.attachment_id,
        path,
    })
}
pub async fn abort(pool: &PgPool, actor: i64, id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    let session: Option<Session> = sqlx::query_as(
        "SELECT * FROM direct_upload_sessions WHERE id=$1 AND account_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    if let Some(s) = session
        && s.state == "pending"
    {
        validate_destination(&mut tx, &s).await?;
        if adapter(&s)?.exists(&s.final_key).await? {
            tx.rollback().await.map_err(db)?;
            complete(pool, actor, id).await?;
            return Ok(());
        }
    }
    let aid:Option<i32>=sqlx::query_scalar("UPDATE direct_upload_sessions SET state='aborted',updated_at=now() WHERE id=$1 AND account_id=$2 AND state='pending' RETURNING attachment_id").bind(id).bind(actor).fetch_optional(&mut *tx).await.map_err(db)?;
    if let Some(aid) = aid {
        sqlx::query("UPDATE attachments SET \"storageState\"='failed',\"storageError\"='direct upload aborted',\"updatedAt\"=now() WHERE id=$1 AND \"storageState\"='pending'").bind(aid).execute(&mut *tx).await.map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    Ok(())
}
pub struct CleanupHandler {
    pub pool: PgPool,
}
#[async_trait::async_trait]
impl JobHandler for CleanupHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        if job.payload_version != 1 {
            return Err(invalid());
        }
        let id: Uuid =
            serde_json::from_value(job.payload.get("session_id").cloned().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let s:Option<Session>=sqlx::query_as("SELECT * FROM direct_upload_sessions WHERE id=$1 AND NOT cleanup_done AND cleanup_after<=now() FOR UPDATE").bind(id).fetch_optional(&mut *tx).await.map_err(db)?;
        if let Some(s) = s {
            validate_destination(&mut tx, &s).await?;
            let store = adapter(&s)?;
            // Recover publication interrupted before ready; preserve final bytes for explicit
            // completion/reconciliation instead of deleting possibly published bytes.
            if s.state == "pending" && !store.exists(&s.final_key).await? {
                sqlx::query("UPDATE direct_upload_sessions SET state='expired',updated_at=now() WHERE id=$1").bind(id).execute(&mut *tx).await.map_err(db)?;
                sqlx::query("UPDATE attachments SET \"storageState\"='failed',\"storageError\"='direct upload expired',\"updatedAt\"=now() WHERE id=$1 AND \"storageState\"='pending'").bind(s.attachment_id).execute(&mut *tx).await.map_err(db)?;
            } else if s.state == "pending" {
                let actor = s.account_id;
                tx.rollback().await.map_err(db)?;
                match complete(&self.pool, actor, id).await {
                    Ok(_) => {}
                    Err(AppError::InvalidInput(_)) => {
                        retire_unpublishable(&self.pool, actor, id).await?
                    }
                    Err(error) => return Err(error),
                }
                return Err(AppError::unavailable(
                    "direct upload",
                    "publication recovered; cleanup retry required",
                ));
            }
            if s.stage_key != format!(".blinko-staging/direct/{id}") {
                return Err(invalid());
            }
            if store.exists(&s.stage_key).await? {
                store
                    .verify(&s.stage_key, id, s.expected_size as u64, &s.content_type)
                    .await?;
                store.cleanup(&s.stage_key).await?;
            }
            sqlx::query(
                "UPDATE direct_upload_sessions SET cleanup_done=true,profile_snapshot=profile_snapshot-'access_key_id'-'secret_access_key',updated_at=now() WHERE id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }
}

// A crash may leave a private final object before permission is revoked. Retire
// only this session's still-pending attachment and independently verified receipt.
async fn retire_unpublishable(pool: &PgPool, actor: i64, id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await.map_err(db)?;
    if !crate::maintenance::shared_transaction(&mut tx).await? {
        return Err(crate::maintenance::paused());
    }
    let s:Session=sqlx::query_as("SELECT * FROM direct_upload_sessions WHERE id=$1 AND account_id=$2 AND state='pending' FOR UPDATE").bind(id).bind(actor).fetch_optional(&mut *tx).await.map_err(db)?.ok_or_else(invalid)?;
    let expected = format!(
        "/api/storage/{}/{}",
        s.profile_snapshot
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(invalid)?,
        s.final_key
    );
    if s.stage_key != format!(".blinko-staging/direct/{id}") {
        return Err(invalid());
    }
    // Lock an existing row before the path reservation, matching catalog writers.
    // Missing/tombstoned rows do not erase the independently recorded receipt.
    let catalog: Option<(Option<i32>, String, String)> = sqlx::query_as(
        "SELECT \"accountId\",path,\"storageState\" FROM attachments WHERE id=$1 FOR UPDATE",
    )
    .bind(s.attachment_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,8585))")
        .bind(&expected)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let actor_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id::bigint=$1)")
            .bind(actor)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    match catalog {
        Some((owner, path, state))
            if path == expected
                && state == "pending"
                && (owner.map(i64::from) == Some(actor) || owner.is_none() && !actor_exists) => {}
        None => {}
        _ => return Err(invalid()),
    }
    let rebound: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE path=$1 AND id<>$2) OR EXISTS(SELECT 1 FROM file_operations WHERE $1 IN (source_path,target_path) AND state IN ('pending','completed'))")
        .bind(&expected).bind(s.attachment_id).fetch_one(&mut *tx).await.map_err(db)?;
    if rebound {
        return Err(invalid());
    }
    validate_destination(&mut tx, &s).await?;
    let store = adapter(&s)?;
    let stage = store
        .verify(&s.stage_key, id, s.expected_size as u64, &s.content_type)
        .await?;
    let final_hash = store
        .verify(&s.final_key, id, s.expected_size as u64, &s.content_type)
        .await?;
    if stage != final_hash {
        return Err(invalid());
    }
    store.cleanup(&s.final_key).await?;
    sqlx::query("UPDATE attachments SET \"storageState\"='failed',\"storageError\"='direct upload authorization revoked',\"updatedAt\"=now() WHERE id=$1 AND \"storageState\"='pending'").bind(s.attachment_id).execute(&mut *tx).await.map_err(db)?;
    sqlx::query("UPDATE direct_upload_sessions SET state='expired',updated_at=now() WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(())
}

// A restored database remaps profile identities to isolated destinations. Never
// let a retained credential snapshot bypass that fence and contact the source.
async fn validate_destination(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    s: &Session,
) -> AppResult<()> {
    let profile = s
        .profile_snapshot
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(invalid)?;
    let matches: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM storage_profiles WHERE id=$1 AND identity=$2)",
    )
    .bind(profile)
    .bind(&s.profile_identity)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if !matches {
        return Err(invalid());
    }
    Ok(())
}

/// Restored pending uploads have no copied staging bytes. Retain their receipt,
/// scrub source credentials and cancel replay without issuing any object IO.
pub async fn fence_after_restore(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> AppResult<()> {
    sqlx::query("UPDATE attachments a SET \"storageState\"='failed',\"storageError\"='direct upload not replayed after restore',\"updatedAt\"=now() WHERE a.\"storageState\"='pending' AND EXISTS(SELECT 1 FROM direct_upload_sessions d WHERE d.attachment_id=a.id AND d.state IN ('pending','publishing'))")
        .execute(&mut **tx).await.map_err(db)?;
    sqlx::query("UPDATE direct_upload_sessions SET state=CASE WHEN state='completed' THEN 'completed' ELSE 'expired' END,cleanup_done=true,profile_snapshot=profile_snapshot-'access_key_id'-'secret_access_key',updated_at=now()")
        .execute(&mut **tx).await.map_err(db)?;
    sqlx::query("UPDATE jobs SET state='dead',lock_token=NULL,lease_expires_at=NULL,last_error='direct upload not replayed after restore',updated_at=now() WHERE kind=$1 AND state IN ('pending','running')")
        .bind(CLEANUP_JOB).execute(&mut **tx).await.map_err(db)?;
    Ok(())
}
