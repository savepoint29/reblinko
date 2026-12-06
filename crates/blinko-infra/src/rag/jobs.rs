use super::{
    config::{self, Generation, db},
    rebuild,
};
use crate::{
    jobs::ClaimedJob,
    worker::{JobHandler, JobHandlerRegistry},
};
use async_trait::async_trait;
use blinko_contract::jobs::{
    EMBEDDING_REBUILD_JOB, EMBEDDING_UPSERT_JOB, EmbeddingJobPayload, EmbeddingRebuildPayload,
};
use blinko_core::{
    AppError, AppResult,
    application::embedding::{CHUNK_VERSION, EmbeddingService, chunk_text},
    domain::embedding::EmbeddingRequest,
};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;
pub struct EmbeddingJobHandler {
    pool: PgPool,
}
impl EmbeddingJobHandler {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
pub fn register(registry: &mut JobHandlerRegistry, pool: PgPool) -> AppResult<()> {
    let handler = Arc::new(EmbeddingJobHandler::new(pool));
    registry.register(EMBEDDING_UPSERT_JOB, handler.clone())?;
    registry.register(EMBEDDING_REBUILD_JOB, handler)
}
async fn lease_current(connection: &mut PgConnection, job: &ClaimedJob) -> AppResult<bool> {
    let valid:Option<bool>=sqlx::query_scalar("SELECT state='running' AND lock_token=$2 AND lease_generation=$3 AND lease_expires_at>now() FROM jobs WHERE id=$1 FOR UPDATE").bind(job.id).bind(job.lock_token).bind(job.lease_generation).fetch_optional(connection).await.map_err(db)?;
    Ok(valid == Some(true))
}
#[async_trait]
impl JobHandler for EmbeddingJobHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        if job.payload_version != 1 {
            return Err(AppError::InvalidInput(
                "unsupported embedding job version".into(),
            ));
        }
        match job.kind.as_str() {
            EMBEDDING_REBUILD_JOB => self.scan(job).await,
            EMBEDDING_UPSERT_JOB => self.upsert(job).await,
            _ => Err(AppError::InvalidInput("unknown embedding job".into())),
        }
    }
}
impl EmbeddingJobHandler {
    async fn scan(&self, job: &ClaimedJob) -> AppResult<()> {
        let p: EmbeddingRebuildPayload = serde_json::from_value(job.payload.clone())
            .map_err(|_| AppError::InvalidInput("invalid rebuild job payload".into()))?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR UPDATE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if !lease_current(&mut tx, job).await? {
            return Ok(());
        }
        let g: Generation = sqlx::query_as("SELECT * FROM rag_generations WHERE id=$1")
            .bind(p.generation_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        if g.state != "building" || g.scan_complete || g.scan_cursor != p.cursor {
            return Ok(());
        }
        let ids: Vec<i32> =
            sqlx::query_scalar("SELECT id FROM notes WHERE id>$1 AND id<=$2 ORDER BY id LIMIT 200")
                .bind(g.scan_cursor)
                .bind(g.scan_max_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(db)?;
        for id in &ids {
            sqlx::query("SELECT rag_enqueue_for_generation(n,g) FROM notes n CROSS JOIN rag_generations g WHERE n.id=$1 AND g.id=$2").bind(id).bind(g.id).execute(&mut *tx).await.map_err(db)?;
        }
        let complete = ids.len() < 200;
        let cursor = ids.last().copied().unwrap_or(g.scan_cursor);
        sqlx::query("UPDATE rag_generations SET scan_cursor=$2,scan_complete=$3 WHERE id=$1")
            .bind(g.id)
            .bind(cursor)
            .bind(complete)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if !complete {
            rebuild::enqueue_scan(&mut tx, g.id, cursor, false).await?;
        }
        rebuild::finalize(&mut tx, g.id).await?;
        tx.commit().await.map_err(db)
    }
    async fn upsert(&self, job: &ClaimedJob) -> AppResult<()> {
        let p: EmbeddingJobPayload = serde_json::from_value(job.payload.clone())
            .map_err(|_| AppError::InvalidInput("invalid embedding job payload".into()))?;
        let g = config::generation(&self.pool, p.generation_id).await?;
        if !matches!(g.state.as_str(), "building" | "active")
            || g.model != p.model
            || g.dimensions != p.dimensions
            || g.chunk_version != p.chunk_version
            || p.chunk_version != CHUNK_VERSION
        {
            return Ok(());
        }
        let source:Option<(String,i64)>=sqlx::query_as("SELECT n.content,n.\"accountId\"::bigint FROM notes n JOIN rag_work w ON w.note_id=n.id AND w.generation_id=$1 WHERE n.id=$2 AND n.revision=$3 AND md5(n.content)=$4 AND NOT n.\"isRecycle\" AND w.revision=n.revision AND w.content_hash=$4 AND w.state='pending'").bind(g.id).bind(p.note_id).bind(p.revision).bind(&p.content_hash).fetch_optional(&self.pool).await.map_err(db)?;
        let Some((text, _account)) = source else {
            let mut tx = self.pool.begin().await.map_err(db)?;
            sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR UPDATE")
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            rebuild::finalize(&mut tx, g.id).await?;
            tx.commit().await.map_err(db)?;
            return Ok(());
        };
        let enabled: bool = sqlx::query_scalar("SELECT enabled FROM rag_settings WHERE id=1")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        let result = async {
            if !enabled {
                return Err(AppError::unavailable("embedding", "disabled"));
            }
            let chunks = chunk_text(&text)?;
            if chunks.is_empty() {
                return Ok((chunks, vec![]));
            }
            let service = EmbeddingService::new(Arc::new(g.provider()?));
            let vectors = service
                .embed(EmbeddingRequest {
                    model: g.model.clone(),
                    dimensions: g.dimensions as usize,
                    texts: chunks.clone(),
                })
                .await
                .map_err(|e| AppError::unavailable("embedding", e.to_string()))?;
            Ok::<_, AppError>((chunks, vectors))
        }
        .await;
        match result {
            Ok((chunks, vectors)) => self.apply(job, &p, &chunks, &vectors).await,
            Err(error) => {
                let mut tx = self.pool.begin().await.map_err(db)?;
                sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR UPDATE")
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
                if lease_current(&mut tx, job).await? {
                    sqlx::query("UPDATE rag_work SET last_error=$5,state=CASE WHEN $6 THEN 'failed' ELSE state END WHERE generation_id=$1 AND note_id=$2 AND revision=$3 AND content_hash=$4 AND state='pending'").bind(g.id).bind(p.note_id).bind(p.revision).bind(&p.content_hash).bind(error.to_string()).bind(job.attempts>=job.max_attempts).execute(&mut *tx).await.map_err(db)?;
                    rebuild::finalize(&mut tx, g.id).await?;
                }
                tx.commit().await.map_err(db)?;
                Err(error)
            }
        }
    }
    async fn apply(
        &self,
        job: &ClaimedJob,
        p: &EmbeddingJobPayload,
        chunks: &[String],
        vectors: &[Vec<f32>],
    ) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR UPDATE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if !lease_current(&mut tx, job).await? {
            return Ok(());
        }
        let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rag_generations WHERE id=$1 AND state IN ('building','active'))").bind(p.generation_id).fetch_one(&mut *tx).await.map_err(db)?;
        if !allowed {
            return Ok(());
        }
        let exists:Option<i32>=sqlx::query_scalar("SELECT id FROM notes WHERE id=$1 AND revision=$2 AND md5(content)=$3 AND NOT \"isRecycle\" AND \"accountId\" IS NOT NULL FOR UPDATE").bind(p.note_id).bind(p.revision).bind(&p.content_hash).fetch_optional(&mut *tx).await.map_err(db)?;
        if exists.is_none() {
            rebuild::finalize(&mut tx, p.generation_id).await?;
            tx.commit().await.map_err(db)?;
            return Ok(());
        }
        sqlx::query("DELETE FROM note_embeddings WHERE generation_id=$1 AND note_id=$2")
            .bind(p.generation_id)
            .bind(p.note_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        for (index, (content, vector)) in chunks.iter().zip(vectors).enumerate() {
            let vector = serde_json::to_string(vector).map_err(db)?;
            sqlx::query("INSERT INTO note_embeddings(generation_id,note_id,chunk_index,revision,content_hash,content,dimensions,embedding) VALUES ($1,$2,$3,$4,$5,$6,$7,$8::text::vector)").bind(p.generation_id).bind(p.note_id).bind(index as i32).bind(p.revision).bind(&p.content_hash).bind(content).bind(p.dimensions).bind(vector).execute(&mut *tx).await.map_err(db)?;
        }
        sqlx::query("UPDATE rag_work SET state='done',last_error=NULL WHERE generation_id=$1 AND note_id=$2 AND revision=$3 AND content_hash=$4").bind(p.generation_id).bind(p.note_id).bind(p.revision).bind(&p.content_hash).execute(&mut *tx).await.map_err(db)?;
        rebuild::finalize(&mut tx, p.generation_id).await?;
        tx.commit().await.map_err(db)
    }
}
