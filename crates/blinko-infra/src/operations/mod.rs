use crate::{
    jobs::{ClaimedJob, enqueue_job},
    worker::{JobHandler, JobHandlerRegistry},
};
use async_trait::async_trait;
use blinko_contract::{
    jobs::JobSpec,
    operations::{NotesTransfer, TransferNote as Dto},
};
use blinko_core::{
    AppError, AppResult,
    domain::operations::{Operation, TransferNote},
    ports::operations::OperationsRepository,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;
pub mod archive;
pub mod backup;
pub mod markdown;
pub mod transfer;
fn db(_: sqlx::Error) -> AppError {
    AppError::unavailable("operations", "operation storage failed")
}
fn invalid(s: &str) -> AppError {
    AppError::InvalidInput(s.into())
}
#[derive(FromRow)]
struct Row {
    id: Uuid,
    kind: String,
    state: String,
    processed: i32,
    total: i32,
    artifact: Option<Value>,
    error_code: Option<String>,
}
impl From<Row> for Operation {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            kind: r.kind,
            state: r.state,
            processed: r.processed,
            total: r.total,
            artifact: r.artifact,
            error_code: r.error_code,
        }
    }
}
const COLS: &str = "id,kind,CASE WHEN state IN ('pending','running') AND EXISTS(SELECT 1 FROM jobs WHERE jobs.id=data_operations.job_id AND jobs.state='dead') THEN 'failed' ELSE state END AS state,processed,total,artifact,CASE WHEN state IN ('pending','running') AND EXISTS(SELECT 1 FROM jobs WHERE jobs.id=data_operations.job_id AND jobs.state='dead') THEN 'worker_attempts_exhausted' ELSE error_code END AS error_code";
#[derive(Clone)]
pub struct Repository {
    pub pool: PgPool,
    pub root: PathBuf,
}
impl Repository {
    pub fn new(pool: PgPool, root: impl Into<PathBuf>) -> Self {
        Self {
            pool,
            root: root.into(),
        }
    }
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
    pub async fn fence<'a>(
        &self,
        job: &ClaimedJob,
        id: Uuid,
    ) -> AppResult<Transaction<'a, Postgres>> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=$1 AND lock_token=$2 AND lease_generation=$3 AND state='running' AND lease_expires_at>clock_timestamp() FOR UPDATE)").bind(job.id).bind(job.lock_token).bind(job.lease_generation).fetch_one(&mut *tx).await.map_err(db)?;
        if !valid {
            return Err(AppError::unavailable(
                "operations",
                "worker lease is no longer current",
            ));
        }
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM data_operations WHERE id=$1 AND job_id=$2 FOR UPDATE",
        )
        .bind(id)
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
        sqlx::query("UPDATE data_operations SET state='running',error_code=NULL,updated_at=now() WHERE id=$1").bind(id).execute(&mut *tx).await.map_err(db)?;
        assert_live_lease(&mut tx, job).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub async fn finish(&self, job: &ClaimedJob, id: Uuid) -> AppResult<()> {
        let mut tx = self.fence(job, id).await?;
        sqlx::query("UPDATE data_operations SET state='succeeded',processed=total,updated_at=now() WHERE id=$1").bind(id).execute(&mut *tx).await.map_err(db)?;
        assert_live_lease(&mut tx, job).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub async fn publish(
        &self,
        job: &ClaimedJob,
        id: Uuid,
        temp: &Path,
        extension: &str,
        content_type: &str,
        total: i32,
    ) -> AppResult<()> {
        let (size, sha) = hash_file(temp).await?;
        let mut tx = self.fence(job, id).await?;
        let name = format!("{id}.{}.{extension}", job.lease_generation);
        tokio::fs::rename(temp, self.root.join(&name))
            .await
            .map_err(|_| invalid("cannot publish operation artifact"))?;
        let artifact = json!({"name":name,"size":size,"sha256":sha,"content_type":content_type});
        sqlx::query("UPDATE data_operations SET state='succeeded',processed=$2,total=$2,artifact=COALESCE(artifact,'{}'::jsonb)||$3,updated_at=now() WHERE id=$1").bind(id).bind(total).bind(artifact).execute(&mut *tx).await.map_err(db)?;
        assert_live_lease(&mut tx, job).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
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
}
#[async_trait]
impl OperationsRepository for Repository {
    async fn create(
        &self,
        owner: i64,
        kind: &str,
        notes: Option<&[TransferNote]>,
    ) -> AppResult<Operation> {
        let owner = i32::try_from(owner).map_err(|_| invalid("account out of range"))?;
        let input = notes.map(|notes| {
            json!(NotesTransfer {
                format: "blinko-notes-v1".into(),
                notes: notes.iter().map(to_dto).collect()
            })
        });
        let id = Uuid::new_v4();
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(owner)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM data_operations WHERE owner_id=$1 AND state IN ('pending','running') AND NOT EXISTS(SELECT 1 FROM jobs WHERE jobs.id=data_operations.job_id AND jobs.state='dead')").bind(owner).fetch_one(&mut *tx).await.map_err(db)?;
        if count >= 4 {
            return Err(invalid("at most four active data operations per account"));
        }
        let total = notes.map_or(0, |n| i32::try_from(n.len()).unwrap_or(1001));
        let job = enqueue_job(&mut tx, &JobSpec::new(kind, json!({"operation_id":id}))).await?;
        let sql = format!(
            "INSERT INTO data_operations(id,owner_id,kind,input,total,job_id) VALUES($1,$2,$3,$4,$5,$6) RETURNING {COLS}"
        );
        let row: Row = sqlx::query_as(&sql)
            .bind(id)
            .bind(owner)
            .bind(kind)
            .bind(input)
            .bind(total)
            .bind(job)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(row.into())
    }
    async fn preflight(
        &self,
        owner: i64,
        batch: &blinko_core::domain::operations::PortableBatch,
    ) -> AppResult<blinko_core::domain::operations::ImportPreview> {
        let p = self.preflight_batch(owner, batch).await?;
        Ok(blinko_core::domain::operations::ImportPreview {
            preview_id: p.preview_id,
            new_count: p.new_count,
            duplicate_count: p.duplicate_count,
            conflict_count: p.conflict_count,
            warnings: p.warnings,
            expires_in_seconds: p.expires_in_seconds,
        })
    }
    async fn submit_preview(&self, owner: i64, id: Uuid) -> AppResult<Operation> {
        Repository::submit_preview(self, owner, id).await
    }
    async fn export_selection(
        &self,
        owner: i64,
        selection: &blinko_core::domain::operations::ExportSelection,
    ) -> AppResult<Operation> {
        self.transfer_export(
            owner,
            &blinko_contract::operations::TransferExportRequest {
                format: selection.format.clone(),
                note_ids: selection.note_ids.clone(),
            },
        )
        .await
    }
    async fn list(&self, owner: i64) -> AppResult<Vec<Operation>> {
        let sql = format!(
            "SELECT {COLS} FROM data_operations WHERE owner_id=$1 ORDER BY created_at DESC LIMIT 50"
        );
        Ok(sqlx::query_as::<_, Row>(&sql)
            .bind(owner as i32)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .into_iter()
            .map(Into::into)
            .collect())
    }
    async fn find(&self, owner: i64, id: Uuid) -> AppResult<Option<Operation>> {
        let sql = format!("SELECT {COLS} FROM data_operations WHERE id=$1 AND owner_id=$2");
        Ok(sqlx::query_as::<_, Row>(&sql)
            .bind(id)
            .bind(owner as i32)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .map(Into::into))
    }
    async fn cancel(&self, owner: i64, id: Uuid) -> AppResult<()> {
        let affected=sqlx::query("UPDATE data_operations SET state='cancelled',updated_at=now() WHERE id=$1 AND owner_id=$2 AND kind<>'backup.create' AND state IN ('pending','running')").bind(id).bind(owner as i32).execute(&self.pool).await.map_err(db)?.rows_affected();
        if affected == 0 {
            return Err(invalid("operation cannot be cancelled"));
        }
        Ok(())
    }
}
pub fn to_dto(n: &TransferNote) -> Dto {
    Dto {
        content: n.content.clone(),
        note_type: n.note_type,
        is_archived: n.is_archived,
        is_recycle: n.is_recycle,
        is_top: n.is_top,
        is_reviewed: n.is_reviewed,
        metadata: n.metadata.clone(),
        sort_order: n.sort_order,
    }
}
pub fn from_dto(n: Dto) -> TransferNote {
    TransferNote {
        content: n.content,
        note_type: n.note_type,
        is_archived: n.is_archived,
        is_recycle: n.is_recycle,
        is_top: n.is_top,
        is_reviewed: n.is_reviewed,
        metadata: n.metadata,
        sort_order: n.sort_order,
    }
}
pub async fn hash_file(path: &Path) -> AppResult<(u64, String)> {
    use tokio::io::AsyncReadExt;
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|_| invalid("cannot read artifact"))?;
    let mut hash = Sha256::new();
    let mut total = 0;
    let mut buffer = vec![0; 65536];
    loop {
        let n = f
            .read(&mut buffer)
            .await
            .map_err(|_| invalid("cannot read artifact"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hash.update(&buffer[..n]);
    }
    Ok((total, hex::encode(hash.finalize())))
}
struct Handler {
    repository: Repository,
    backup: Option<backup::BackupConfig>,
}
#[async_trait]
impl JobHandler for Handler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        if job.payload_version != 1 {
            return Err(invalid("unsupported operation job version"));
        }
        let id = job.payload["operation_id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| invalid("invalid operation job"))?;
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM data_operations WHERE id=$1 AND job_id=$2")
                .bind(id)
                .bind(job.id)
                .fetch_optional(&self.repository.pool)
                .await
                .map_err(db)?;
        if matches!(state.as_deref(), Some("cancelled" | "succeeded" | "failed")) {
            return Ok(());
        }
        self.repository.begin(job, id).await?;
        let result = match job.kind.as_str() {
            "import.notes" => self.import(job, id).await,
            "export.notes" => self.export(job, id).await,
            "backup.create" => {
                backup::create(
                    &self.repository,
                    self.backup
                        .as_ref()
                        .ok_or_else(|| invalid("backup configuration unavailable"))?,
                    job,
                    id,
                )
                .await
            }
            _ => Err(invalid("unsupported data operation")),
        };
        if result.is_err() {
            // Record a safe terminal state on the final attempt only; otherwise the
            // durable input/checkpoint resumes under the next worker lease.
            let state = if job.attempts >= job.max_attempts {
                "failed"
            } else {
                "pending"
            };
            let error_code = if matches!(&result,Err(AppError::InvalidInput(message)) if message==markdown::HTML_RESOURCE_ERROR)
            {
                "unsupported_html_resources"
            } else {
                "operation_failed"
            };
            if let Ok(mut tx) = self.repository.fence(job, id).await {
                sqlx::query("UPDATE data_operations SET state=$2,error_code=$3,updated_at=now() WHERE id=$1").bind(id).bind(state).bind(error_code).execute(&mut *tx).await.map_err(db)?;
                tx.commit().await.map_err(db)?;
            }
        }
        result
    }
}

pub async fn write_private(path: &Path, bytes: &[u8]) -> AppResult<()> {
    use tokio::io::AsyncWriteExt;
    let mut o = tokio::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    o.mode(0o600);
    let mut f = o
        .open(path)
        .await
        .map_err(|_| invalid("cannot stage private artifact"))?;
    f.write_all(bytes)
        .await
        .map_err(|_| invalid("cannot stage private artifact"))?;
    f.sync_all()
        .await
        .map_err(|_| invalid("cannot sync private artifact"))?;
    Ok(())
}
pub fn register(
    registry: &mut JobHandlerRegistry,
    pool: PgPool,
    root: PathBuf,
    config: backup::BackupConfig,
) -> AppResult<()> {
    let handler = Arc::new(Handler {
        repository: Repository::new(pool, root),
        backup: Some(config),
    });
    for kind in ["import.notes", "export.notes", "backup.create"] {
        registry.register(kind, handler.clone())?
    }
    Ok(())
}

async fn assert_live_lease(tx: &mut Transaction<'_, Postgres>, job: &ClaimedJob) -> AppResult<()> {
    let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=$1 AND lock_token=$2 AND lease_generation=$3 AND state='running' AND lease_expires_at>clock_timestamp())").bind(job.id).bind(job.lock_token).bind(job.lease_generation).fetch_one(&mut **tx).await.map_err(db)?;
    if !live {
        return Err(invalid("worker lease expired before operation commit"));
    }
    Ok(())
}
