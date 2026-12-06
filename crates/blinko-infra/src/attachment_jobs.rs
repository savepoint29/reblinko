use std::sync::Arc;

use async_trait::async_trait;
use blinko_contract::jobs::{
    ATTACHMENT_OBJECT_CLEANUP_JOB, ATTACHMENT_OBJECT_DELETE_JOB, AttachmentObjectJobPayload,
};
use blinko_core::{AppError, AppResult, ports::storage::ObjectStorage};
use sqlx::{FromRow, PgPool};

use crate::{
    jobs::ClaimedJob,
    worker::{JobHandler, JobHandlerRegistry},
};

const ATTACHMENT_JOB_PAYLOAD_VERSION: i32 = 1;

/// The attachment row a cleanup job is allowed to act on.
///
/// Only these four fields matter, and each of them is a guard: `account_id` and
/// `path` prove the object the payload names is still the object this row owns, and
/// `storage_state` proves the row is still waiting for exactly this job. A row that
/// moved on is not an error - it is evidence that another writer already resolved it.
#[derive(Clone, Debug)]
pub struct AttachmentState {
    pub id: i64,
    pub account_id: Option<i64>,
    pub path: String,
    pub storage_state: String,
}

/// The two writes an attachment job needs, and nothing else.
///
/// The handler's logic - re-read the row, refuse stale work, delete the object, then
/// delete the row - is identical on both engines. Only the SQL differs, because the
/// columns are quoted differently and the timestamps have different types, so the
/// seam belongs here rather than in a duplicated handler.
#[async_trait]
pub trait AttachmentJobStore: Send + Sync {
    async fn load(&self, attachment_id: i64) -> AppResult<Option<AttachmentState>>;

    async fn record_error(
        &self,
        state: &AttachmentState,
        expected_state: &str,
        message: &str,
    ) -> AppResult<()>;

    async fn hard_delete(&self, state: &AttachmentState, expected_state: &str) -> AppResult<()>;
}

#[derive(Clone)]
pub struct AttachmentObjectJobHandler {
    store: Arc<dyn AttachmentJobStore>,
    storage: Arc<dyn ObjectStorage>,
    expected_state: &'static str,
}

impl std::fmt::Debug for AttachmentObjectJobHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachmentObjectJobHandler")
            .field("expected_state", &self.expected_state)
            .finish_non_exhaustive()
    }
}

impl AttachmentObjectJobHandler {
    pub(crate) fn new(
        store: Arc<dyn AttachmentJobStore>,
        storage: Arc<dyn ObjectStorage>,
        expected_state: &'static str,
    ) -> Self {
        Self {
            store,
            storage,
            expected_state,
        }
    }

    async fn handle_claimed(&self, job: &ClaimedJob) -> AppResult<()> {
        if job.payload_version != ATTACHMENT_JOB_PAYLOAD_VERSION {
            return Err(AppError::InvalidInput(format!(
                "unsupported attachment job payload version {}",
                job.payload_version
            )));
        }

        let payload: AttachmentObjectJobPayload = serde_json::from_value(job.payload.clone())
            .map_err(|error| {
                AppError::InvalidInput(format!("invalid attachment job payload: {error}"))
            })?;

        let Some(current) = self.store.load(payload.attachment_id).await? else {
            // Metadata already reconciled. Never delete based only on a stale payload.
            return Ok(());
        };

        if current.account_id != payload.account_id
            || current.path != payload.path
            || current.storage_state != self.expected_state
        {
            // The authoritative row changed after enqueue. Treat this stale job as
            // terminal success without destructive I/O.
            return Ok(());
        }

        let storage = self
            .storage
            .snapshot()
            .await?
            .unwrap_or_else(|| self.storage.clone());
        let key = storage.key_for_path(&current.path)?;
        if let Err(error) = storage.delete(&key).await {
            let message = format!("storage delete failed: {error}");
            self.store
                .record_error(&current, self.expected_state, &message)
                .await?;
            return Err(error);
        }

        self.store
            .hard_delete(&current, self.expected_state)
            .await?;

        Ok(())
    }
}

#[async_trait]
impl JobHandler for AttachmentObjectJobHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        self.handle_claimed(job).await
    }
}

pub fn register_attachment_job_handlers(
    registry: &mut JobHandlerRegistry,
    pool: PgPool,
    storage: Arc<dyn ObjectStorage>,
) -> AppResult<()> {
    let store: Arc<dyn AttachmentJobStore> = Arc::new(PgAttachmentJobStore { pool });
    register_pair(registry, store, storage)
}

/// Registers both kinds against one store.
///
/// Exposed so the embedded engine reuses the handler rather than keeping a second
/// copy of the delete-then-reconcile sequence.
pub fn register_pair(
    registry: &mut JobHandlerRegistry,
    store: Arc<dyn AttachmentJobStore>,
    storage: Arc<dyn ObjectStorage>,
) -> AppResult<()> {
    registry.register(
        ATTACHMENT_OBJECT_DELETE_JOB,
        Arc::new(AttachmentObjectJobHandler::new(
            store.clone(),
            storage.clone(),
            "delete_pending",
        )),
    )?;
    registry.register(
        ATTACHMENT_OBJECT_CLEANUP_JOB,
        Arc::new(AttachmentObjectJobHandler::new(store, storage, "failed")),
    )?;
    Ok(())
}

struct PgAttachmentJobStore {
    pool: PgPool,
}

#[derive(Debug, FromRow)]
struct AttachmentStateRow {
    id: i64,
    account_id: Option<i64>,
    path: String,
    storage_state: String,
}

impl From<AttachmentStateRow> for AttachmentState {
    fn from(row: AttachmentStateRow) -> Self {
        Self {
            id: row.id,
            account_id: row.account_id,
            path: row.path,
            storage_state: row.storage_state,
        }
    }
}

#[async_trait]
impl AttachmentJobStore for PgAttachmentJobStore {
    async fn load(&self, attachment_id: i64) -> AppResult<Option<AttachmentState>> {
        sqlx::query_as::<_, AttachmentStateRow>(
            r#"
            SELECT
                "id"::BIGINT AS id,
                "accountId"::BIGINT AS account_id,
                "path",
                "storageState" AS storage_state
            FROM "attachments"
            WHERE "id" = $1
            "#,
        )
        .bind(attachment_id)
        .fetch_optional(&self.pool)
        .await
        .map(|row| row.map(AttachmentState::from))
        .map_err(db_error)
    }

    async fn record_error(
        &self,
        state: &AttachmentState,
        expected_state: &str,
        message: &str,
    ) -> AppResult<()> {
        sqlx::query(
            r#"
            UPDATE "attachments"
            SET "storageError" = $5,
                "updatedAt" = now()
            WHERE "id" = $1
              AND "accountId" IS NOT DISTINCT FROM $2
              AND "path" = $3
              AND "storageState" = $4
            "#,
        )
        .bind(state.id)
        .bind(state.account_id)
        .bind(&state.path)
        .bind(expected_state)
        .bind(message)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(db_error)
    }

    async fn hard_delete(&self, state: &AttachmentState, expected_state: &str) -> AppResult<()> {
        sqlx::query(
            r#"
            DELETE FROM "attachments"
            WHERE "id" = $1
              AND "accountId" IS NOT DISTINCT FROM $2
              AND "path" = $3
              AND "storageState" = $4
            "#,
        )
        .bind(state.id)
        .bind(state.account_id)
        .bind(&state.path)
        .bind(expected_state)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(db_error)
    }
}

#[cfg(test)]
fn local_storage_key(path: &str) -> AppResult<blinko_core::ports::storage::StorageKey> {
    if path.starts_with("/api/s3file/") {
        return Err(AppError::InvalidInput(
            "S3/R2 attachment cleanup is not supported in P5".to_owned(),
        ));
    }
    let relative = path.strip_prefix("/api/file/").ok_or_else(|| {
        AppError::InvalidInput(format!("unsupported attachment storage path: {path}"))
    })?;
    blinko_core::ports::storage::StorageKey::parse(relative.to_owned())
}

fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("postgres attachment jobs", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::local_storage_key;

    #[test]
    fn local_storage_path_mapping_is_strict() {
        assert_eq!(
            local_storage_key("/api/file/uploads/a.txt")
                .expect("local path")
                .as_str(),
            "uploads/a.txt"
        );
        assert!(local_storage_key("/api/s3file/uploads/a.txt").is_err());
        assert!(local_storage_key("/api/file/../escape").is_err());
        assert!(local_storage_key("/other/uploads/a.txt").is_err());
    }
}
