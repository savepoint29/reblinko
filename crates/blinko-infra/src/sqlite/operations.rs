//! Data operations on the embedded engine: request, run, publish, download.
//!
//! This is the SQLite counterpart of `crate::operations`. It covers
//! `backup.create` end to end and nothing else, because the other two kinds are
//! not ported yet:
//!
//! - `import.notes` / `export.notes` depend on `portable_transfer_namespace`,
//!   `portable_note_sources`, lateral joins over JSON text and PostgreSQL
//!   timestamp formatting. Porting them means porting the portability format
//!   itself, not just two queries. [`OperationsRepository::create`] therefore
//!   refuses those kinds with an explicit "not implemented for the embedded
//!   engine" error rather than inserting a row whose job has no handler and
//!   would die on its final attempt.
//!
//! What `backup.create` does here is deliberately different from PostgreSQL:
//! PostgreSQL shells out to `pg_dump` and wraps the dump plus the attachment
//! directory in a ZIP. SQLite's equivalent is `VACUUM INTO` (see
//! [`super::backup`]), which already writes a transactionally consistent
//! database file and verifies it. The artifact is that file, not a ZIP holding
//! it: an operator can open it directly with `sqlite3`, and wrapping it would
//! only add a decompression step before the first thing anyone does with it.
//!
//! ## Why the maintenance window is advisory here
//!
//! PostgreSQL takes `maintenance_state` to stop writes while `pg_dump` runs.
//! `VACUUM INTO` reads a consistent snapshot without blocking writers, so on this
//! engine the row serialises two concurrent backups and answers
//! `GET /api/v2/maintenance`. It does **not** gate note writes, and the code does
//! not pretend otherwise.

use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::operations::{Operation, TransferNote},
    ports::operations::OperationsRepository,
};
use serde_json::json;
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

use crate::{
    jobs::ClaimedJob,
    worker::{JobHandler, JobHandlerRegistry},
};

/// The operation kinds the embedded engine can run.
pub const BACKUP_JOB: &str = "backup.create";
pub const IMPORT_JOB: &str = "import.notes";
pub const EXPORT_JOB: &str = "export.notes";

/// How long a maintenance window is held before another backup may take it over.
///
/// The backup itself is a single `VACUUM INTO`, so this is not a progress
/// deadline - it is the bound on how long a crashed process can keep the window.
const MAINTENANCE_TTL_MILLIS: i64 = 15 * 60 * 1000;

pub(super) fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("operations", error.to_string())
}

pub(super) fn invalid(message: &str) -> AppError {
    AppError::InvalidInput(message.to_owned())
}

pub(super) fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// The projection every read uses.
///
/// `state` is derived, not stored: a pending or running operation whose job is
/// `dead` can never advance, and reporting it as "running" forever is how a UI
/// ends up with a spinner nobody can clear. PostgreSQL does the same with the
/// same `CASE`, including the error code that explains the stop.
pub(super) const COLUMNS: &str = r#"
    "id","kind",
    CASE WHEN "state" IN ('pending','running')
              AND EXISTS(SELECT 1 FROM "jobs"
                          WHERE "jobs"."id"="data_operations"."job_id"
                            AND "jobs"."state"='dead')
         THEN 'failed' ELSE "state" END AS "state",
    "processed","total","artifact",
    CASE WHEN "state" IN ('pending','running')
              AND EXISTS(SELECT 1 FROM "jobs"
                          WHERE "jobs"."id"="data_operations"."job_id"
                            AND "jobs"."state"='dead')
         THEN 'worker_attempts_exhausted' ELSE "error_code" END AS "error_code"
"#;

#[derive(FromRow)]
pub(super) struct Row {
    id: String,
    kind: String,
    state: String,
    processed: i64,
    total: i64,
    artifact: Option<String>,
    error_code: Option<String>,
}

impl Row {
    pub(super) fn into_operation(self) -> AppResult<Operation> {
        let id = Uuid::parse_str(&self.id)
            .map_err(|_| AppError::unavailable("operations", "operation id is not a UUID"))?;
        let artifact = match self.artifact {
            Some(text) => Some(
                serde_json::from_str(&text)
                    .map_err(|_| AppError::unavailable("operations", "artifact is not JSON"))?,
            ),
            None => None,
        };
        Ok(Operation {
            id,
            kind: self.kind,
            state: self.state,
            processed: i32::try_from(self.processed).unwrap_or(i32::MAX),
            total: i32::try_from(self.total).unwrap_or(i32::MAX),
            artifact,
            error_code: self.error_code,
        })
    }
}

#[derive(Clone)]
pub struct Repository {
    pub pool: SqlitePool,
    pub root: PathBuf,
}

impl Repository {
    #[must_use]
    pub fn new(pool: SqlitePool, root: impl Into<PathBuf>) -> Self {
        Self {
            pool,
            root: root.into(),
        }
    }

    /// Creates the private artifact directory, mirroring the PostgreSQL repository:
    /// it must not be a symlink, and it must not be world-readable.
    pub async fn prepare(&self) -> AppResult<()> {
        tokio::fs::create_dir_all(&self.root)
            .await
            .map_err(|_| invalid("cannot create private operations directory"))?;
        if tokio::fs::symlink_metadata(&self.root)
            .await
            .map_err(|_| invalid("cannot inspect operations directory"))?
            .file_type()
            .is_symlink()
        {
            return Err(invalid("operations directory must not be a symlink"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))
                .await
                .map_err(|_| invalid("cannot secure operations directory"))?;
        }
        Ok(())
    }

    /// Opens a transaction that is only usable while `job`'s lease is still the
    /// current one and the operation is still active.
    ///
    /// PostgreSQL takes `FOR UPDATE` here. SQLite has no row locks; its write lock
    /// is what makes the `UPDATE` that follows the serialisation point, and a
    /// competing writer gets `SQLITE_BUSY` instead of a lost update. The lease
    /// check is still worth doing before that update: it turns "another worker
    /// already owns this job" into one clear error instead of a partial write.
    pub async fn fence<'a>(
        &self,
        job: &ClaimedJob,
        id: Uuid,
    ) -> AppResult<Transaction<'a, Sqlite>> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !lease_is_live(&mut tx, job).await? {
            return Err(AppError::unavailable(
                "operations",
                "worker lease is no longer current",
            ));
        }
        let state: Option<String> = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "state" FROM "data_operations" WHERE "id"=? AND "job_id"=?"#,
        )
        .bind(id.to_string())
        .bind(job.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        if !matches!(state.as_deref(), Some("pending" | "running")) {
            return Err(invalid("operation is no longer active"));
        }
        Ok(tx)
    }

    pub async fn begin(&self, job: &ClaimedJob, id: Uuid) -> AppResult<()> {
        let mut tx = self.fence(job, id).await?;
        sqlx::query::<Sqlite>(
            r#"UPDATE "data_operations" SET "state"='running',"error_code"=NULL,"updated_at"=? WHERE "id"=?"#,
        )
        .bind(now_millis())
        .bind(id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        assert_live_lease(&mut tx, job).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    /// Moves a staged file into the artifact directory and records it.
    ///
    /// The artifact name is `{id}.{lease_generation}.{extension}`: an id prefix
    /// that [`Self::download`] re-checks, and a generation so a retry cannot
    /// overwrite a file a concurrent download is streaming.
    pub async fn publish(
        &self,
        job: &ClaimedJob,
        id: Uuid,
        staged: &Path,
        extension: &str,
        content_type: &str,
        total: i32,
    ) -> AppResult<()> {
        let (size, sha) = hash_file(staged).await?;
        let name = format!("{id}.{}.{extension}", job.lease_generation);
        let mut tx = self.fence(job, id).await?;
        tokio::fs::rename(staged, self.root.join(&name))
            .await
            .map_err(|_| invalid("cannot publish operation artifact"))?;
        // The directory is 0700, but the archive holds password hashes and the JWT
        // signing key, so the file is closed down as well. `rename` keeps the staged
        // file's mode, and the staged file was created by SQLite, not by us.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(
                self.root.join(&name),
                std::fs::Permissions::from_mode(0o600),
            )
            .await
            .map_err(|_| invalid("cannot secure operation artifact"))?;
        }
        let artifact = json!({
            "name": name,
            "size": size,
            "sha256": sha,
            "content_type": content_type,
        });
        // Merge rather than replace: an import records its new/duplicate/conflict
        // counts in `artifact` while it works, and overwriting the column here would
        // delete the progress a client has already been shown. PostgreSQL does the same
        // with `COALESCE(artifact,'{}'::jsonb)||$3`.
        let existing: Option<String> = sqlx::query_scalar::<Sqlite, Option<String>>(
            r#"SELECT "artifact" FROM "data_operations" WHERE "id"=?"#,
        )
        .bind(id.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .flatten();
        let merged =
            match existing.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()) {
                Some(serde_json::Value::Object(mut map)) => {
                    if let serde_json::Value::Object(extra) = artifact {
                        map.extend(extra);
                    }
                    serde_json::Value::Object(map)
                }
                _ => artifact,
            };
        sqlx::query::<Sqlite>(
            r#"UPDATE "data_operations"
                  SET "state"='succeeded',"processed"=?,"total"=?,"artifact"=?,"updated_at"=?
                WHERE "id"=?"#,
        )
        .bind(total)
        .bind(total)
        .bind(merged.to_string())
        .bind(now_millis())
        .bind(id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        assert_live_lease(&mut tx, job).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    /// Resolves a downloadable artifact, re-verifying size and digest on every
    /// request.
    ///
    /// The stored hash is not decoration: an artifact that changed on disk after it
    /// was published (a truncated copy, a restored directory, a hand-edited file)
    /// must not be served as if it were the verified backup.
    pub async fn download(&self, op: &Operation) -> AppResult<(PathBuf, String)> {
        if op.state != "succeeded" {
            return Err(invalid("operation artifact is not ready"));
        }
        let artifact = op
            .artifact
            .as_ref()
            .ok_or_else(|| invalid("operation has no artifact"))?;
        let name = artifact["name"]
            .as_str()
            .ok_or_else(|| invalid("artifact unavailable"))?;
        if !name.starts_with(&format!("{}.", op.id)) || name.contains('/') || name.contains('\\') {
            return Err(invalid("invalid artifact path"));
        }
        let path = self.root.join(name);
        let meta = tokio::fs::symlink_metadata(&path).await.map_err(|_| {
            AppError::NotFound("artifact unavailable after retention or restore".into())
        })?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(invalid("invalid artifact"));
        }
        let (size, sha) = hash_file(&path).await?;
        if artifact["size"].as_u64() != Some(size) || artifact["sha256"].as_str() != Some(&sha) {
            return Err(invalid("artifact verification failed"));
        }
        Ok((
            path,
            artifact["content_type"]
                .as_str()
                .unwrap_or("application/octet-stream")
                .into(),
        ))
    }

    /// Where an attempt stages its output before publishing.
    pub(super) fn staging_path(&self, id: Uuid, lease_generation: i64) -> PathBuf {
        self.root.join(format!("{id}.{lease_generation}.partial"))
    }

    /// Takes the single maintenance window, or reports that someone else holds it.
    pub async fn acquire_maintenance(&self, token: &str, ttl_millis: i64) -> AppResult<()> {
        let now = now_millis();
        let affected = sqlx::query::<Sqlite>(
            r#"UPDATE "maintenance_state"
                  SET "owner_token"=?,"expires_at"=?,"started_at"=?,"reason"='backup'
                WHERE "id"=1
                  AND ("owner_token" IS NULL OR "owner_token"='' OR "expires_at" IS NULL
                       OR "expires_at"<=?)"#,
        )
        .bind(token)
        .bind(now.saturating_add(ttl_millis))
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(db)?
        .rows_affected();
        if affected != 1 {
            return Err(AppError::unavailable(
                "operations",
                "another maintenance window is active",
            ));
        }
        Ok(())
    }

    pub async fn extend_maintenance(&self, token: &str, ttl_millis: i64) -> AppResult<()> {
        let affected = sqlx::query::<Sqlite>(
            r#"UPDATE "maintenance_state" SET "expires_at"=? WHERE "id"=1 AND "owner_token"=?"#,
        )
        .bind(now_millis().saturating_add(ttl_millis))
        .bind(token)
        .execute(&self.pool)
        .await
        .map_err(db)?
        .rows_affected();
        if affected != 1 {
            return Err(AppError::unavailable(
                "operations",
                "maintenance window is no longer held",
            ));
        }
        Ok(())
    }

    /// Releases the window. Idempotent: a worker that already lost the window must
    /// not fail the job it just finished because of it.
    pub async fn release_maintenance(&self, token: &str) -> AppResult<()> {
        sqlx::query::<Sqlite>(
            r#"UPDATE "maintenance_state"
                  SET "owner_token"=NULL,"expires_at"=NULL,"started_at"=NULL,"reason"=NULL
                WHERE "id"=1 AND "owner_token"=?"#,
        )
        .bind(token)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    pub async fn maintenance_active(&self) -> AppResult<bool> {
        sqlx::query_scalar::<Sqlite, bool>(
            r#"SELECT EXISTS(SELECT 1 FROM "maintenance_state"
                              WHERE "id"=1 AND "owner_token" IS NOT NULL
                                AND "expires_at">?)"#,
        )
        .bind(now_millis())
        .fetch_one(&self.pool)
        .await
        .map_err(db)
    }
}

pub(super) async fn lease_is_live(
    tx: &mut Transaction<'_, Sqlite>,
    job: &ClaimedJob,
) -> AppResult<bool> {
    sqlx::query_scalar::<Sqlite, bool>(
        r#"SELECT EXISTS(SELECT 1 FROM "jobs"
                          WHERE "id"=? AND "lock_token"=? AND "lease_generation"=?
                            AND "state"='running' AND "lease_expires_at">?)"#,
    )
    .bind(job.id)
    .bind(job.lock_token.to_string())
    .bind(job.lease_generation)
    .bind(now_millis())
    .fetch_one(&mut **tx)
    .await
    .map_err(db)
}

pub(super) async fn assert_live_lease(
    tx: &mut Transaction<'_, Sqlite>,
    job: &ClaimedJob,
) -> AppResult<()> {
    if lease_is_live(tx, job).await? {
        Ok(())
    } else {
        Err(invalid("worker lease expired before operation commit"))
    }
}

#[async_trait]
impl OperationsRepository for Repository {
    async fn create(
        &self,
        owner: i64,
        kind: &str,
        notes: Option<&[TransferNote]>,
    ) -> AppResult<Operation> {
        // `create` dispatches to the real implementation of each kind instead of
        // writing a row and hoping a handler exists. An `import.notes` request carries
        // note DTOs, which become a v1 document and take the same
        // preflight-then-submit path a direct upload takes, so the two entries cannot
        // disagree about duplicates.
        match kind {
            BACKUP_JOB => {
                if notes.is_some() {
                    return Err(invalid("a backup carries no note payload"));
                }
            }
            IMPORT_JOB => {
                let notes = notes.ok_or_else(|| invalid("an import requires notes"))?;
                let document = blinko_contract::operations::NotesTransfer {
                    format: "blinko-notes-v1".into(),
                    notes: notes.iter().map(crate::operations::to_dto).collect(),
                };
                let bytes =
                    serde_json::to_vec(&document).map_err(|_| invalid("invalid note payload"))?;
                let preview = self.preflight_json(owner, &bytes).await?;
                let id = Uuid::parse_str(&preview.preview_id)
                    .map_err(|_| invalid("invalid preview id"))?;
                return self.submit_import_preview(owner, id).await;
            }
            EXPORT_JOB => {
                if notes.is_some() {
                    return Err(invalid("an export carries a selection, not notes"));
                }
                return self
                    .create_export(
                        owner,
                        &blinko_contract::operations::TransferExportRequest {
                            format: "json".into(),
                            note_ids: None,
                        },
                    )
                    .await;
            }
            _ => return Err(invalid("unsupported data operation")),
        }
        let id = Uuid::new_v4();
        let mut tx = self.pool.begin().await.map_err(db)?;
        // The account row is touched first so a request for an account that does not
        // exist fails here rather than at the `data_operations` foreign key, where the
        // message would be about a constraint instead of the missing account.
        let exists: bool = sqlx::query_scalar::<Sqlite, bool>(
            r#"SELECT EXISTS(SELECT 1 FROM "accounts" WHERE "id"=?)"#,
        )
        .bind(owner)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !exists {
            return Err(AppError::NotFound("account not found".into()));
        }
        let active: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "data_operations"
                WHERE "owner_id"=? AND "state" IN ('pending','running')
                  AND NOT EXISTS(SELECT 1 FROM "jobs"
                                  WHERE "jobs"."id"="data_operations"."job_id"
                                    AND "jobs"."state"='dead')"#,
        )
        .bind(owner)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if active >= 4 {
            return Err(invalid("at most four active data operations per account"));
        }
        let payload = json!({"operation_id": id.to_string()}).to_string();
        let job_id: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "jobs"("kind","payload","payload_version") VALUES(? ,? ,1) RETURNING "id""#,
        )
        .bind(kind)
        .bind(&payload)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let row: Row = sqlx::query_as::<Sqlite, Row>(&format!(
            r#"INSERT INTO "data_operations"("id","owner_id","kind","job_id","created_at","updated_at")
               VALUES(?,?,?,?,?,?) RETURNING {COLUMNS}"#
        ))
        .bind(id.to_string())
        .bind(owner)
        .bind(kind)
        .bind(job_id)
        .bind(now_millis())
        .bind(now_millis())
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        row.into_operation()
    }

    async fn preflight(
        &self,
        owner: i64,
        batch: &blinko_core::domain::operations::PortableBatch,
    ) -> AppResult<blinko_core::domain::operations::ImportPreview> {
        let preview = Repository::preflight_batch(self, owner, batch).await?;
        Ok(blinko_core::domain::operations::ImportPreview {
            preview_id: preview.preview_id,
            new_count: preview.new_count,
            duplicate_count: preview.duplicate_count,
            conflict_count: preview.conflict_count,
            warnings: preview.warnings,
            expires_in_seconds: preview.expires_in_seconds,
        })
    }

    async fn submit_preview(&self, owner: i64, id: Uuid) -> AppResult<Operation> {
        Repository::submit_import_preview(self, owner, id).await
    }

    async fn export_selection(
        &self,
        owner: i64,
        selection: &blinko_core::domain::operations::ExportSelection,
    ) -> AppResult<Operation> {
        Repository::create_export(
            self,
            owner,
            &blinko_contract::operations::TransferExportRequest {
                format: selection.format.clone(),
                note_ids: selection.note_ids.clone(),
            },
        )
        .await
    }

    async fn list(&self, owner: i64) -> AppResult<Vec<Operation>> {
        let rows = sqlx::query_as::<Sqlite, Row>(&format!(
            r#"SELECT {COLUMNS} FROM "data_operations" WHERE "owner_id"=?
               ORDER BY "created_at" DESC,"id" LIMIT 50"#
        ))
        .bind(owner)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter().map(Row::into_operation).collect()
    }

    async fn find(&self, owner: i64, id: Uuid) -> AppResult<Option<Operation>> {
        let row = sqlx::query_as::<Sqlite, Row>(&format!(
            r#"SELECT {COLUMNS} FROM "data_operations" WHERE "id"=? AND "owner_id"=?"#
        ))
        .bind(id.to_string())
        .bind(owner)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        row.map(Row::into_operation).transpose()
    }

    async fn cancel(&self, owner: i64, id: Uuid) -> AppResult<()> {
        // `backup.create` is excluded for the same reason as in PostgreSQL: the
        // maintenance window is already open by the time it is cancellable, and
        // abandoning it mid-run would leave the window held with no owner.
        let affected = sqlx::query::<Sqlite>(
            r#"UPDATE "data_operations" SET "state"='cancelled',"updated_at"=?
                WHERE "id"=? AND "owner_id"=? AND "kind"<>'backup.create'
                  AND "state" IN ('pending','running')"#,
        )
        .bind(now_millis())
        .bind(id.to_string())
        .bind(owner)
        .execute(&self.pool)
        .await
        .map_err(db)?
        .rows_affected();
        if affected == 0 {
            return Err(invalid("operation cannot be cancelled"));
        }
        Ok(())
    }
}

/// Runs one operation to completion.
///
/// The failure path writes a terminal `failed` state only on the last attempt;
/// earlier attempts go back to `pending` so the durable input is resumed under the
/// next lease instead of the operation being abandoned after one transient error.
pub(super) struct Handler {
    pub(super) repository: Repository,
}

#[async_trait]
impl JobHandler for Handler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        if job.payload_version != 1 {
            return Err(invalid("unsupported operation job version"));
        }
        let id = job.payload["operation_id"]
            .as_str()
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or_else(|| invalid("invalid operation job"))?;
        let state: Option<String> = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "state" FROM "data_operations" WHERE "id"=? AND "job_id"=?"#,
        )
        .bind(id.to_string())
        .bind(job.id)
        .fetch_optional(&self.repository.pool)
        .await
        .map_err(db)?;
        if matches!(state.as_deref(), Some("cancelled" | "succeeded" | "failed")) {
            return Ok(());
        }
        self.repository.begin(job, id).await?;
        let result = match job.kind.as_str() {
            BACKUP_JOB => self.backup(job, id).await,
            IMPORT_JOB => self.import(job, id).await,
            EXPORT_JOB => self.export(job, id).await,
            _ => Err(invalid("unsupported data operation")),
        };
        if result.is_err() {
            let state = if job.attempts >= job.max_attempts {
                "failed"
            } else {
                "pending"
            };
            if let Ok(mut tx) = self.repository.fence(job, id).await {
                sqlx::query::<Sqlite>(
                    r#"UPDATE "data_operations" SET "state"=?,"error_code"='operation_failed',"updated_at"=? WHERE "id"=?"#,
                )
                .bind(state)
                .bind(now_millis())
                .bind(id.to_string())
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                tx.commit().await.map_err(db)?;
            }
        }
        result
    }
}

impl Handler {
    async fn backup(&self, job: &ClaimedJob, id: Uuid) -> AppResult<()> {
        let token = Uuid::new_v4().to_string();
        self.repository
            .acquire_maintenance(&token, MAINTENANCE_TTL_MILLIS)
            .await?;
        let staged = self.repository.staging_path(id, job.lease_generation);
        let result = async {
            // A previous attempt may have died after writing a partial file.
            // `VACUUM INTO` refuses to overwrite, so leaving it would make every
            // retry fail with a message about an existing target.
            match tokio::fs::symlink_metadata(&staged).await {
                Ok(meta) => {
                    if !meta.is_file() {
                        return Err(invalid("staging path is not a regular file"));
                    }
                    tokio::fs::remove_file(&staged)
                        .await
                        .map_err(|_| invalid("cannot clear the previous staging file"))?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(invalid("cannot inspect the staging path")),
            }
            let written = super::backup::backup_to(&self.repository.pool, &staged).await?;
            let total = i32::try_from(written.tables).unwrap_or(i32::MAX);
            self.repository
                .publish(job, id, &staged, "db", "application/vnd.sqlite3", total)
                .await
        }
        .await;
        let released = self.repository.release_maintenance(&token).await;
        result?;
        released?;
        Ok(())
    }
}

/// Registers the embedded operation handlers and prepares the artifact directory.
pub async fn register(
    registry: &mut JobHandlerRegistry,
    pool: SqlitePool,
    root: impl Into<PathBuf>,
) -> AppResult<()> {
    let repository = Repository::new(pool, root);
    repository.prepare().await?;
    let handler = Arc::new(Handler { repository });
    for kind in [BACKUP_JOB, IMPORT_JOB, EXPORT_JOB] {
        registry.register(kind, handler.clone())?;
    }
    Ok(())
}

async fn hash_file(path: &Path) -> AppResult<(u64, String)> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| invalid("cannot read artifact"))?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = vec![0; 65536];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|_| invalid("cannot read artifact"))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hash.update(&buffer[..read]);
    }
    Ok((total, hex::encode(hash.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::{auth, queue::SqliteJobQueue, queue::SqliteWriteBarrier, schema};
    use crate::worker::WorkerConfig;
    use serde_json::Value;
    use sqlx::sqlite::SqlitePoolOptions;

    const OWNER: i64 = 7;

    fn unique(name: &str) -> String {
        format!("blinko-sqlite-operations-{}-{name}", std::process::id())
    }

    /// Clears a previous run's leftovers. Best effort on purpose: the pool does not
    /// exist yet, so a Windows share violation here says nothing about the code.
    fn remove_leftovers(path: &Path) {
        for suffix in ["", "-wal", "-shm"] {
            let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
            let _ = std::fs::remove_file(&candidate);
        }
    }

    /// Closes the pool, then removes the files.
    ///
    /// The close is not tidiness. Windows refuses to unlink a file that is still open
    /// (error 32), while POSIX allows it - so without this every test in this module
    /// fails on a Windows host and passes on the Linux CI that measured them.
    async fn close_and_remove(pool: &SqlitePool, path: &Path) {
        pool.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
            if candidate.exists() {
                std::fs::remove_file(&candidate).expect("cleanup");
            }
        }
    }

    /// A file-backed database: `VACUUM INTO` is a silent no-op against an in-memory
    /// one (see `sqlite::backup`), so a memory fixture would pass every check except
    /// the one that matters.
    async fn fixture(name: &str) -> (Repository, PathBuf) {
        let database = std::env::temp_dir().join(format!("{}.db", unique(name)));
        remove_leftovers(&database);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}?mode=rwc", database.display()))
            .await
            .expect("file-backed sqlite connects");
        let _: String = sqlx::query_scalar::<Sqlite, String>("PRAGMA journal_mode=WAL")
            .fetch_one(&pool)
            .await
            .expect("wal mode");
        for statement in auth::SCHEMA
            .iter()
            .chain(schema::ALL)
            .chain(schema::OPERATIONS_SLICE)
            .chain(schema::TRANSFER_SLICE)
        {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "accounts"("id","name","password") VALUES(?,'owner','x')"#,
        )
        .bind(OWNER)
        .execute(&pool)
        .await
        .expect("account");
        let root = std::env::temp_dir().join(format!("{}-artifacts", unique(name)));
        let repository = Repository::new(pool, root);
        repository.prepare().await.expect("artifact root");
        (repository, database)
    }

    /// A job row in the state a worker leaves behind while it holds the lease.
    async fn seed_running_job(repository: &Repository, kind: &str, payload: Value) -> ClaimedJob {
        let token = Uuid::new_v4();
        let id: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "jobs"("kind","payload","payload_version","state","attempts",
                                   "lock_token","lease_generation","lease_expires_at",
                                   "available_at","created_at","updated_at")
               VALUES(?,?,1,'running',1,?,1,?,?,?,?) RETURNING "id""#,
        )
        .bind(kind)
        .bind(payload.to_string())
        .bind(token.to_string())
        .bind(now_millis() + 60_000)
        .bind(now_millis())
        .bind(now_millis())
        .bind(now_millis())
        .fetch_one(&repository.pool)
        .await
        .expect("job row");
        ClaimedJob {
            id,
            kind: kind.to_owned(),
            payload,
            payload_version: 1,
            attempts: 1,
            max_attempts: 5,
            lock_token: token,
            lease_generation: 1,
            lease_expires_at_millis: now_millis() + 60_000,
        }
    }

    async fn seed_operation(repository: &Repository, job: &ClaimedJob) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "data_operations"("id","owner_id","kind","job_id","created_at","updated_at")
               VALUES(?,?,?,?,?,?)"#,
        )
        .bind(id.to_string())
        .bind(OWNER)
        .bind(&job.kind)
        .bind(job.id)
        .bind(now_millis())
        .bind(now_millis())
        .execute(&repository.pool)
        .await
        .expect("operation row");
        id
    }

    #[tokio::test]
    async fn create_enqueues_the_job_and_the_row_together() {
        let (repository, database) = fixture("create").await;
        let operation = repository
            .create(OWNER, BACKUP_JOB, None)
            .await
            .expect("create");

        assert_eq!(operation.kind, BACKUP_JOB);
        assert_eq!(operation.state, "pending");
        assert!(operation.artifact.is_none());

        let (kind, payload): (String, String) = sqlx::query_as::<Sqlite, (String, String)>(
            r#"SELECT "kind","payload" FROM "jobs" WHERE "id"=(
                 SELECT "job_id" FROM "data_operations" WHERE "id"=?)"#,
        )
        .bind(operation.id.to_string())
        .fetch_one(&repository.pool)
        .await
        .expect("job row");
        assert_eq!(kind, BACKUP_JOB);
        let payload: Value = serde_json::from_str(&payload).expect("payload is JSON");
        assert_eq!(payload["operation_id"], operation.id.to_string());

        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn create_routes_each_kind_to_its_real_implementation() {
        let (repository, database) = fixture("kinds").await;

        // An export with no selection is the "send me everything" entry point both
        // engines offer; it must reach `create_export`, not a placeholder.
        let export = repository
            .create(OWNER, EXPORT_JOB, None)
            .await
            .expect("export is implemented");
        assert_eq!(export.kind, EXPORT_JOB);
        assert_eq!(export.state, "pending");
        let input: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "input" FROM "data_operations" WHERE "id"=?"#,
        )
        .bind(export.id.to_string())
        .fetch_one(&repository.pool)
        .await
        .expect("export input");
        let input: Value = serde_json::from_str(&input).expect("input is JSON");
        assert_eq!(input["format"], "json");
        assert!(input["note_ids"].is_null());

        // An import with no payload cannot be routed anywhere: there is nothing to
        // preview. Refusing at the boundary beats queueing a job that dies later.
        let error = repository
            .create(OWNER, IMPORT_JOB, None)
            .await
            .expect_err("an import without notes must be refused");
        assert!(error.to_string().contains("requires notes"), "{error}");

        // And with notes it becomes a real operation whose total is the note count,
        // which only happens if it went through preflight and submit.
        let notes = vec![
            TransferNote {
                content: "one".into(),
                note_type: 0,
                is_archived: false,
                is_recycle: false,
                is_top: false,
                is_reviewed: false,
                metadata: None,
                sort_order: 0,
            },
            TransferNote {
                content: "two".into(),
                note_type: 0,
                is_archived: false,
                is_recycle: false,
                is_top: false,
                is_reviewed: false,
                metadata: None,
                sort_order: 0,
            },
        ];
        let import = repository
            .create(OWNER, IMPORT_JOB, Some(&notes))
            .await
            .expect("import is implemented");
        assert_eq!(import.kind, IMPORT_JOB);
        assert_eq!(import.total, 2, "the preview counted both notes");

        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn create_refuses_an_account_that_does_not_exist() {
        let (repository, database) = fixture("owner").await;
        let error = repository
            .create(999, BACKUP_JOB, None)
            .await
            .expect_err("missing account must be refused");
        assert!(matches!(error, AppError::NotFound(_)), "{error}");
        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn create_refuses_a_fifth_active_operation() {
        let (repository, database) = fixture("limit").await;
        for _ in 0..4 {
            repository
                .create(OWNER, BACKUP_JOB, None)
                .await
                .expect("first four are allowed");
        }
        let error = repository
            .create(OWNER, BACKUP_JOB, None)
            .await
            .expect_err("the fifth must be refused");
        assert!(error.to_string().contains("at most four"), "{error}");
        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn a_dead_job_reports_its_operation_as_failed() {
        let (repository, database) = fixture("dead").await;
        let operation = repository
            .create(OWNER, BACKUP_JOB, None)
            .await
            .expect("create");
        sqlx::query::<Sqlite>(
            r#"UPDATE "jobs" SET "state"='dead' WHERE "id"=(
                 SELECT "job_id" FROM "data_operations" WHERE "id"=?)"#,
        )
        .bind(operation.id.to_string())
        .execute(&repository.pool)
        .await
        .expect("kill job");

        let listed = repository.list(OWNER).await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, "failed");
        assert_eq!(
            listed[0].error_code.as_deref(),
            Some("worker_attempts_exhausted")
        );

        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn cancel_refuses_a_backup_and_accepts_nothing_that_is_not_active() {
        let (repository, database) = fixture("cancel").await;
        let operation = repository
            .create(OWNER, BACKUP_JOB, None)
            .await
            .expect("create");

        // The maintenance window may already be open, so a backup is not cancellable -
        // the same rule `OperationsService` states for PostgreSQL.
        let error = repository
            .cancel(OWNER, operation.id)
            .await
            .expect_err("backup must not be cancellable");
        assert!(error.to_string().contains("cannot be cancelled"), "{error}");

        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn publish_then_download_verifies_the_artifact() {
        let (repository, database) = fixture("download").await;
        let job = seed_running_job(&repository, BACKUP_JOB, json!({"operation_id": "x"})).await;
        let id = seed_operation(&repository, &job).await;

        let staged = repository.staging_path(id, job.lease_generation);
        tokio::fs::write(&staged, b"backup bytes")
            .await
            .expect("stage");
        repository
            .publish(&job, id, &staged, "db", "application/vnd.sqlite3", 3)
            .await
            .expect("publish");

        let operation = repository
            .find(OWNER, id)
            .await
            .expect("find")
            .expect("operation exists");
        assert_eq!(operation.state, "succeeded");
        assert_eq!(operation.processed, 3);
        let (path, content_type) = repository.download(&operation).await.expect("download");
        assert_eq!(content_type, "application/vnd.sqlite3");
        assert_eq!(tokio::fs::read(&path).await.expect("read"), b"backup bytes");
        // A published archive holds credentials; the directory is 0700, and the file
        // must not be wider than that either.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "artifact mode {mode:o}");
        }

        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn download_refuses_a_tampered_artifact() {
        let (repository, database) = fixture("tampered").await;
        let job = seed_running_job(&repository, BACKUP_JOB, json!({"operation_id": "x"})).await;
        let id = seed_operation(&repository, &job).await;
        let staged = repository.staging_path(id, job.lease_generation);
        tokio::fs::write(&staged, b"backup bytes")
            .await
            .expect("stage");
        repository
            .publish(&job, id, &staged, "db", "application/vnd.sqlite3", 1)
            .await
            .expect("publish");

        let operation = repository
            .find(OWNER, id)
            .await
            .expect("find")
            .expect("operation exists");
        let name = operation.artifact.as_ref().expect("artifact")["name"]
            .as_str()
            .expect("name")
            .to_owned();
        tokio::fs::write(repository.root.join(name), b"different bytes")
            .await
            .expect("overwrite artifact");

        let error = repository
            .download(&operation)
            .await
            .expect_err("a modified artifact must not be served");
        assert!(error.to_string().contains("verification failed"), "{error}");

        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn download_refuses_an_artifact_name_that_escapes_the_directory() {
        let (repository, database) = fixture("traversal").await;
        let operation = Operation {
            id: Uuid::new_v4(),
            kind: BACKUP_JOB.into(),
            state: "succeeded".into(),
            processed: 1,
            total: 1,
            artifact: Some(json!({
                "name": "../secret.db",
                "size": 1,
                "sha256": "00",
                "content_type": "application/vnd.sqlite3"
            })),
            error_code: None,
        };
        let error = repository
            .download(&operation)
            .await
            .expect_err("a traversal name must be refused");
        assert!(
            error.to_string().contains("invalid artifact path"),
            "{error}"
        );
        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn the_maintenance_window_is_exclusive_and_expires() {
        let (repository, database) = fixture("maintenance").await;
        assert!(!repository.maintenance_active().await.expect("idle"));

        repository
            .acquire_maintenance("first", MAINTENANCE_TTL_MILLIS)
            .await
            .expect("first window");
        assert!(repository.maintenance_active().await.expect("active"));
        let error = repository
            .acquire_maintenance("second", MAINTENANCE_TTL_MILLIS)
            .await
            .expect_err("a second window must be refused");
        assert!(
            error.to_string().contains("another maintenance window"),
            "{error}"
        );

        // An expired window is takeable again: a crashed process must not lock the
        // operator out until someone edits the database by hand.
        sqlx::query::<Sqlite>(r#"UPDATE "maintenance_state" SET "expires_at"=? WHERE "id"=1"#)
            .bind(now_millis() - 1)
            .execute(&repository.pool)
            .await
            .expect("expire window");
        assert!(!repository.maintenance_active().await.expect("expired"));
        repository
            .acquire_maintenance("second", MAINTENANCE_TTL_MILLIS)
            .await
            .expect("takeover");

        repository
            .release_maintenance("second")
            .await
            .expect("release");
        assert!(!repository.maintenance_active().await.expect("released"));

        close_and_remove(&repository.pool, &database).await;
    }

    #[tokio::test]
    async fn a_drained_backup_job_leaves_a_downloadable_archive() {
        let (repository, database) = fixture("drain").await;
        sqlx::query::<Sqlite>(r#"INSERT INTO "notes"("content","accountId") VALUES('kept',7)"#)
            .execute(&repository.pool)
            .await
            .expect("note");
        let operation = repository
            .create(OWNER, BACKUP_JOB, None)
            .await
            .expect("create");

        let mut registry = JobHandlerRegistry::new();
        register(&mut registry, repository.pool.clone(), &repository.root)
            .await
            .expect("register");
        let report = crate::worker::drain_once(
            &SqliteJobQueue::new(repository.pool.clone()),
            &SqliteWriteBarrier::new(),
            &registry,
            WorkerConfig::default(),
            crate::worker::DrainBudget::default(),
        )
        .await
        .expect("drain");

        assert_eq!(report.succeeded, 1, "the backup job must run");
        let operation = repository
            .find(OWNER, operation.id)
            .await
            .expect("find")
            .expect("operation exists");
        assert_eq!(operation.state, "succeeded");
        assert!(operation.total > 0, "tables were counted");

        let (path, _) = repository.download(&operation).await.expect("download");
        // The artifact is a database file, so the check that it is usable is that it
        // opens and still contains the note the backup was taken over.
        let restored = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}?mode=ro", path.display()))
            .await
            .expect("archive opens");
        let content: String =
            sqlx::query_scalar::<Sqlite, String>(r#"SELECT "content" FROM "notes" LIMIT 1"#)
                .fetch_one(&restored)
                .await
                .expect("note in archive");
        assert_eq!(content, "kept");
        restored.close().await;

        assert!(
            !repository.maintenance_active().await.expect("window"),
            "the window must be released even though the job succeeded"
        );
        close_and_remove(&repository.pool, &database).await;
    }
}
