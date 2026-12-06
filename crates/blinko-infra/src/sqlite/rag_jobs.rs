//! Embedding job processing for the SQLite backend.
//!
//! This closes the loop the enqueue slice opened:
//!
//! ```text
//! note write -> [enqueue ✅] -> [this module] -> [search ✅]
//! ```
//!
//! The PostgreSQL handler lives in `rag::jobs` and is written against `PgPool`
//! with SQL that assumes a `vector` column, `md5()` in the engine, `FOR UPDATE`
//! row locks and a plpgsql trigger that publishes a generation. None of that
//! survives the move, so the handler is rewritten rather than translated:
//!
//! | PostgreSQL | SQLite here |
//! |---|---|
//! | `md5(n.content)` in the predicate | md5 computed in Rust on the one candidate |
//! | `$8::text::vector` | little-endian `f32` BLOB (`sqlite::blob`) |
//! | `FOR UPDATE` on the settings row | single writer; settlement is compare-and-set |
//! | `rebuild::finalize` publishes from a trigger | `finalize` publishes from code |
//!
//! ## Rebuild
//!
//! `embedding.rebuild` is registered: one job scans a 200-note page, enqueues an
//! upsert per note, advances `scan_cursor` and, on the last page, lets `finalize`
//! publish. The scan lives here because it needs the same lease check and the same
//! `finalize`; the lifecycle entry points (`start`/`cancel`/`resume`/`coverage`)
//! live in `rag_lifecycle`.
//!
//! ## Publication
//!
//! `finalize` is copied from PostgreSQL, including the order of the checks: only a
//! `building` generation whose scan finished, whose work queue is empty and whose
//! notes all carry a vector at their current revision may become `active`. The one
//! predicate that changes is the content hash: PostgreSQL compares `md5(content)`
//! per note in SQL; SQLite would have to hash every note in Rust on every job,
//! which is quadratic. The equivalent guarantee is enforced by
//! `notes_revision_monotonic` (see `sqlite::schema`): content cannot change without
//! moving `revision`, so "done at the current revision" *is* "vector matches the
//! current content".

use async_trait::async_trait;
use blinko_contract::jobs::{
    EMBEDDING_REBUILD_JOB, EMBEDDING_UPSERT_JOB, EmbeddingJobPayload, EmbeddingRebuildPayload,
};
use blinko_core::{
    AppError, AppResult,
    application::embedding::{CHUNK_VERSION, EmbeddingService, chunk_text},
    domain::embedding::EmbeddingRequest,
    ports::embedding::EmbeddingProvider,
};
use md5::{Digest, Md5};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use std::{sync::Arc, time::Duration};

use super::{
    blob,
    rag_enqueue::{self, EnqueueRequest},
};
use crate::{
    jobs::ClaimedJob,
    rag::provider::OpenAiEmbeddingProvider,
    worker::{JobHandler, JobHandlerRegistry},
};

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite embedding", error.to_string())
}

fn invalid_config() -> AppError {
    AppError::InvalidInput("invalid embedding configuration".into())
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Must stay md5: the hash is compared against values the write path stored.
fn md5_hex(content: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}

/// A generation row, carrying only what the handler reads.
#[derive(Clone, Debug)]
pub struct SqliteGeneration {
    pub id: i64,
    pub state: String,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub dimensions: i64,
    pub timeout_ms: i64,
    pub chunk_version: i64,
    pub scan_complete: bool,
}

impl SqliteGeneration {
    /// Credentials never leave the provider: `EmbeddingError` carries a category,
    /// not a body, so a failed embedding cannot leak the key into `last_error`.
    pub fn provider(&self) -> AppResult<OpenAiEmbeddingProvider> {
        OpenAiEmbeddingProvider::new(
            &self.base_url,
            &self.api_key,
            Duration::from_millis(u64::try_from(self.timeout_ms).map_err(|_| invalid_config())?),
        )
        .map_err(|_| invalid_config())
    }
}

/// Where the handler gets a provider from.
///
/// A trait rather than a direct `OpenAiEmbeddingProvider` field: the tests need a
/// deterministic vector source, and reaching the real API from a unit test would
/// make the suite depend on the network and on a key.
#[async_trait]
pub trait EmbeddingProviderFactory: Send + Sync {
    async fn build(&self, generation: &SqliteGeneration) -> AppResult<Arc<dyn EmbeddingProvider>>;
}

/// Builds the production OpenAI-compatible provider from the generation row.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenAiProviderFactory;

#[async_trait]
impl EmbeddingProviderFactory for OpenAiProviderFactory {
    async fn build(&self, generation: &SqliteGeneration) -> AppResult<Arc<dyn EmbeddingProvider>> {
        Ok(Arc::new(generation.provider()?))
    }
}

pub async fn generation(pool: &SqlitePool, id: i64) -> AppResult<SqliteGeneration> {
    let row = sqlx::query::<Sqlite>(
        r#"SELECT "id","state","protocol","base_url","model","api_key","dimensions",
                  "timeout_ms","chunk_version","scan_complete"
             FROM "rag_generations" WHERE "id"=?"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Err(AppError::unavailable(
            "sqlite embedding",
            format!("embedding generation {id} does not exist"),
        ));
    };
    Ok(SqliteGeneration {
        id: row.try_get("id").map_err(db)?,
        state: row.try_get("state").map_err(db)?,
        protocol: row.try_get("protocol").map_err(db)?,
        base_url: row.try_get("base_url").map_err(db)?,
        model: row.try_get("model").map_err(db)?,
        api_key: row.try_get("api_key").map_err(db)?,
        dimensions: row.try_get("dimensions").map_err(db)?,
        timeout_ms: row.try_get("timeout_ms").map_err(db)?,
        chunk_version: row.try_get("chunk_version").map_err(db)?,
        scan_complete: row.try_get("scan_complete").map_err(db)?,
    })
}

/// True while the job's lease is still ours. Every write path re-checks it, so a
/// job whose lease was reclaimed cannot apply vectors under the new owner.
async fn lease_current(tx: &mut Transaction<'_, Sqlite>, job: &ClaimedJob) -> AppResult<bool> {
    let valid: bool = sqlx::query_scalar::<Sqlite, bool>(
        r#"SELECT EXISTS(
             SELECT 1 FROM "jobs"
              WHERE "id"=? AND "state"='running' AND "lock_token"=?
                AND "lease_generation"=? AND "lease_expires_at">?)"#,
    )
    .bind(job.id)
    .bind(job.lock_token.to_string())
    .bind(job.lease_generation)
    .bind(now_millis())
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    Ok(valid)
}

/// Publishes a generation once it is complete. Mirrors `rag::rebuild::finalize`.
pub(super) async fn finalize(
    tx: &mut Transaction<'_, Sqlite>,
    generation_id: i64,
) -> AppResult<()> {
    let ready: bool = sqlx::query_scalar::<Sqlite, bool>(
        r#"SELECT EXISTS(
             SELECT 1 FROM "rag_generations"
              WHERE "id"=? AND "state"='building' AND "scan_complete")"#,
    )
    .bind(generation_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if !ready {
        return Ok(());
    }

    let row = sqlx::query::<Sqlite>(
        r#"SELECT sum(CASE WHEN "state"='pending' THEN 1 ELSE 0 END) AS pending,
                  sum(CASE WHEN "state"='failed'  THEN 1 ELSE 0 END) AS failed
             FROM "rag_work" WHERE "generation_id"=?"#,
    )
    .bind(generation_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    let pending: i64 = row
        .try_get::<Option<i64>, _>("pending")
        .map_err(db)?
        .unwrap_or(0);
    let failed: i64 = row
        .try_get::<Option<i64>, _>("failed")
        .map_err(db)?
        .unwrap_or(0);
    if pending > 0 {
        return Ok(());
    }
    if failed > 0 {
        sqlx::query::<Sqlite>(
            r#"UPDATE "rag_generations" SET "state"='failed' WHERE "id"=? AND "state"='building'"#,
        )
        .bind(generation_id)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        return Ok(());
    }

    // Coverage by revision, which is equivalent to PostgreSQL's `md5(content)`
    // comparison only because content cannot move without a revision bump.
    let missing: bool = sqlx::query_scalar::<Sqlite, bool>(
        r#"SELECT EXISTS(
             SELECT 1 FROM "notes" n
              WHERE n."accountId" IS NOT NULL AND NOT n."isRecycle"
                AND trim(n."content")<>''
                AND NOT EXISTS(
                      SELECT 1 FROM "rag_work" w
                       WHERE w."generation_id"=? AND w."note_id"=n."id"
                         AND w."revision"=n."revision" AND w."state"='done'))"#,
    )
    .bind(generation_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if missing {
        return Ok(());
    }

    sqlx::query::<Sqlite>(
        r#"UPDATE "rag_generations" SET "state"='retired'
            WHERE "state"='active' AND "id"<>?"#,
    )
    .bind(generation_id)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    sqlx::query::<Sqlite>(
        r#"UPDATE "rag_generations" SET "state"='active' WHERE "id"=? AND "state"='building'"#,
    )
    .bind(generation_id)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    sqlx::query::<Sqlite>(r#"UPDATE "rag_settings" SET "active_generation"=? WHERE "id"=1"#)
        .bind(generation_id)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    Ok(())
}

pub struct SqliteEmbeddingJobHandler {
    pool: SqlitePool,
    factory: Arc<dyn EmbeddingProviderFactory>,
}

impl SqliteEmbeddingJobHandler {
    #[must_use]
    pub fn new(pool: SqlitePool, factory: Arc<dyn EmbeddingProviderFactory>) -> Self {
        Self { pool, factory }
    }

    /// Production wiring: vectors come from the generation's OpenAI-compatible
    /// endpoint.
    #[must_use]
    pub fn openai(pool: SqlitePool) -> Self {
        Self::new(pool, Arc::new(OpenAiProviderFactory))
    }

    fn names_generation(p: &EmbeddingJobPayload, g: &SqliteGeneration) -> bool {
        matches!(g.state.as_str(), "building" | "active")
            && g.model == p.model
            && g.dimensions == i64::from(p.dimensions)
            && g.chunk_version == i64::from(p.chunk_version)
            && p.chunk_version == CHUNK_VERSION
    }

    /// The note body, if the payload still describes it. The hash is verified in
    /// Rust because SQLite has no `md5()`: a stale payload must not embed the
    /// current text under the old revision.
    async fn source(&self, p: &EmbeddingJobPayload) -> AppResult<Option<String>> {
        let content: Option<String> = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT n."content" FROM "notes" n
                 JOIN "rag_work" w ON w."note_id"=n."id" AND w."generation_id"=?
                WHERE n."id"=? AND n."revision"=?
                  AND n."accountId" IS NOT NULL AND NOT n."isRecycle"
                  AND w."revision"=n."revision" AND w."content_hash"=?
                  AND w."state"='pending'"#,
        )
        .bind(p.generation_id)
        .bind(p.note_id)
        .bind(p.revision)
        .bind(&p.content_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        Ok(content.filter(|text| md5_hex(text) == p.content_hash))
    }

    async fn upsert(&self, job: &ClaimedJob) -> AppResult<()> {
        let p: EmbeddingJobPayload = serde_json::from_value(job.payload.clone())
            .map_err(|_| AppError::InvalidInput("invalid embedding job payload".into()))?;
        let g = generation(&self.pool, p.generation_id).await?;

        if !Self::names_generation(&p, &g) {
            // A payload from an older configuration is dropped, not embedded: its
            // vectors would carry the wrong model's dimensions.
            return Ok(());
        }

        let Some(text) = self.source(&p).await? else {
            // The note moved on or left the scope while the job waited. Settle the
            // generation so a stuck `pending` row cannot block publication.
            let mut tx = self.pool.begin().await.map_err(db)?;
            finalize(&mut tx, g.id).await?;
            tx.commit().await.map_err(db)?;
            return Ok(());
        };

        let enabled: Option<bool> = sqlx::query_scalar::<Sqlite, bool>(
            r#"SELECT "enabled" FROM "rag_settings" WHERE "id"=1"#,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        let result = async {
            if enabled != Some(true) {
                return Err(AppError::unavailable("embedding", "disabled"));
            }
            let chunks = chunk_text(&text)?;
            if chunks.is_empty() {
                return Ok((chunks, Vec::new()));
            }
            let provider = self.factory.build(&g).await?;
            let service = EmbeddingService::new(provider);
            let vectors = service
                .embed(EmbeddingRequest {
                    model: g.model.clone(),
                    dimensions: usize::try_from(g.dimensions).unwrap_or(0),
                    texts: chunks.clone(),
                })
                .await
                .map_err(|error| AppError::unavailable("embedding", error.to_string()))?;
            Ok::<_, AppError>((chunks, vectors))
        }
        .await;

        match result {
            Ok((chunks, vectors)) => self.apply(job, &p, &chunks, &vectors).await,
            Err(error) => {
                self.record_failure(job, &p, &error).await?;
                Err(error)
            }
        }
    }

    /// Records why an attempt failed and, on the last attempt, marks the work row
    /// failed so `finalize` can stop waiting for it.
    async fn record_failure(
        &self,
        job: &ClaimedJob,
        p: &EmbeddingJobPayload,
        error: &AppError,
    ) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if lease_current(&mut tx, job).await? {
            sqlx::query::<Sqlite>(
                r#"UPDATE "rag_work"
                      SET "last_error"=?,
                          "state"=CASE WHEN ? THEN 'failed' ELSE "state" END
                    WHERE "generation_id"=? AND "note_id"=? AND "revision"=?
                      AND "content_hash"=? AND "state"='pending'"#,
            )
            .bind(error.to_string())
            .bind(job.attempts >= job.max_attempts)
            .bind(p.generation_id)
            .bind(p.note_id)
            .bind(p.revision)
            .bind(&p.content_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            finalize(&mut tx, p.generation_id).await?;
        }
        tx.commit().await.map_err(db)
    }

    /// One page of the generation scan: enqueue an upsert per note in the window,
    /// advance the cursor, and publish if this was the last page.
    ///
    /// Same page size and cursor rule as PostgreSQL (200, `id > cursor`), because a
    /// different batch size would change how long a rebuild holds the writer and how
    /// often `finalize` runs - both visible to an operator as "the rebuild stalls".
    async fn scan(&self, job: &ClaimedJob) -> AppResult<()> {
        let p: EmbeddingRebuildPayload = serde_json::from_value(job.payload.clone())
            .map_err(|_| AppError::InvalidInput("invalid rebuild job payload".into()))?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        // A reclaimed lease must not advance the cursor: the new owner would then
        // skip the page this job was supposed to write.
        if !lease_current(&mut tx, job).await? {
            return Ok(());
        }

        let row = sqlx::query::<Sqlite>(
            r#"SELECT "state","scan_cursor","scan_max_id","scan_complete",
                      "model","dimensions","chunk_version"
                 FROM "rag_generations" WHERE "id"=?"#,
        )
        .bind(p.generation_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some(row) = row else {
            return Ok(());
        };
        let state: String = row.try_get("state").map_err(db)?;
        let cursor: i64 = row.try_get("scan_cursor").map_err(db)?;
        let scan_max_id: i64 = row.try_get("scan_max_id").map_err(db)?;
        let scan_complete: bool = row.try_get("scan_complete").map_err(db)?;
        let model: String = row.try_get("model").map_err(db)?;
        let dimensions: i64 = row.try_get("dimensions").map_err(db)?;
        let chunk_version: i64 = row.try_get("chunk_version").map_err(db)?;
        // A stale page - retired generation, finished scan, or a cursor that moved -
        // is a no-op rather than an error: retries must be harmless.
        if state != "building" || scan_complete || cursor != i64::from(p.cursor) {
            return Ok(());
        }

        let notes = sqlx::query::<Sqlite>(
            r#"SELECT "id","content","accountId","isRecycle","revision" FROM "notes"
                WHERE "id">? AND "id"<=? ORDER BY "id" LIMIT 200"#,
        )
        .bind(cursor)
        .bind(scan_max_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;

        for note in &notes {
            let note_id: i64 = note.try_get("id").map_err(db)?;
            let content: String = note.try_get("content").map_err(db)?;
            let account_id: Option<i64> = note.try_get("accountId").map_err(db)?;
            let is_recycle: bool = note.try_get("isRecycle").map_err(db)?;
            let revision: i64 = note.try_get("revision").map_err(db)?;
            rag_enqueue::enqueue_note(
                &mut tx,
                &EnqueueRequest {
                    generation_id: p.generation_id,
                    note_id,
                    revision,
                    content: &content,
                    is_recycle,
                    account_id,
                    model: &model,
                    dimensions,
                    chunk_version,
                },
            )
            .await?;
        }

        let complete = notes.len() < 200;
        let next_cursor = notes
            .last()
            .map(|row| row.try_get::<i64, _>("id"))
            .transpose()
            .map_err(db)?
            .unwrap_or(cursor);
        sqlx::query::<Sqlite>(
            r#"UPDATE "rag_generations" SET "scan_cursor"=?,"scan_complete"=? WHERE "id"=?"#,
        )
        .bind(next_cursor)
        .bind(complete)
        .bind(p.generation_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        if !complete {
            super::rag_lifecycle::enqueue_scan(&mut tx, p.generation_id, next_cursor, false)
                .await?;
        }
        finalize(&mut tx, p.generation_id).await?;
        tx.commit().await.map_err(db)
    }

    async fn apply(
        &self,
        job: &ClaimedJob,
        p: &EmbeddingJobPayload,
        chunks: &[String],
        vectors: &[Vec<f32>],
    ) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !lease_current(&mut tx, job).await? {
            return Ok(());
        }

        let allowed: bool = sqlx::query_scalar::<Sqlite, bool>(
            r#"SELECT EXISTS(
                 SELECT 1 FROM "rag_generations"
                  WHERE "id"=? AND "state" IN ('building','active'))"#,
        )
        .bind(p.generation_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !allowed {
            return Ok(());
        }

        // Re-read the note inside the write transaction: between the embed call and
        // here the note may have been edited, recycled or deleted, and writing
        // vectors for the old text would leave them stale but looking fresh.
        let content: Option<String> = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "content" FROM "notes"
                WHERE "id"=? AND "revision"=? AND NOT "isRecycle" AND "accountId" IS NOT NULL"#,
        )
        .bind(p.note_id)
        .bind(p.revision)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        match content {
            Some(text) if md5_hex(&text) == p.content_hash => {}
            _ => {
                finalize(&mut tx, p.generation_id).await?;
                tx.commit().await.map_err(db)?;
                return Ok(());
            }
        }

        sqlx::query::<Sqlite>(
            r#"DELETE FROM "note_embeddings" WHERE "generation_id"=? AND "note_id"=?"#,
        )
        .bind(p.generation_id)
        .bind(p.note_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        for (index, (chunk, vector)) in chunks.iter().zip(vectors).enumerate() {
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "note_embeddings"(
                     "generation_id","note_id","chunk_index","revision",
                     "content_hash","content","dimensions","embedding")
                   VALUES(?,?,?,?,?,?,?,?)"#,
            )
            .bind(p.generation_id)
            .bind(p.note_id)
            .bind(i64::try_from(index).unwrap_or(i64::MAX))
            .bind(p.revision)
            .bind(&p.content_hash)
            .bind(chunk)
            .bind(i64::try_from(vector.len()).unwrap_or(0))
            .bind(blob::encode(vector))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }

        sqlx::query::<Sqlite>(
            r#"UPDATE "rag_work" SET "state"='done', "last_error"=NULL
                WHERE "generation_id"=? AND "note_id"=? AND "revision"=?"#,
        )
        .bind(p.generation_id)
        .bind(p.note_id)
        .bind(p.revision)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        finalize(&mut tx, p.generation_id).await?;
        tx.commit().await.map_err(db)
    }
}

#[async_trait]
impl JobHandler for SqliteEmbeddingJobHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        if job.payload_version != 1 {
            return Err(AppError::InvalidInput(
                "unsupported embedding job version".into(),
            ));
        }
        match job.kind.as_str() {
            EMBEDDING_UPSERT_JOB => self.upsert(job).await,
            EMBEDDING_REBUILD_JOB => self.scan(job).await,
            _ => Err(AppError::InvalidInput("unknown embedding job".into())),
        }
    }
}

/// Registers both kinds. `embedding.rebuild` drives the generation scan, so the
/// lifecycle in `rag_lifecycle` is reachable from the queue rather than only from
/// tests.
pub fn register(
    registry: &mut JobHandlerRegistry,
    handler: Arc<SqliteEmbeddingJobHandler>,
) -> AppResult<()> {
    registry.register(EMBEDDING_UPSERT_JOB, handler.clone())?;
    registry.register(EMBEDDING_REBUILD_JOB, handler)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        queue::JobQueue,
        sqlite::{
            queue::{SqliteJobQueue, SqliteWriteBarrier},
            rag::SqliteRagRepository,
            rag_enqueue::{self, EnqueueRequest},
            schema,
        },
        worker::{DrainBudget, JobHandlerRegistry, WorkerConfig, drain_once, worker_tick_with},
    };
    use blinko_core::domain::embedding::{EmbeddingError, EmbeddingResult};
    use blinko_core::ports::rag::RagRepository;

    /// Returns the vector it was constructed with for every chunk, so a test can
    /// assert exact distances instead of "some rows exist".
    struct FixedProvider(Vec<f32>);

    #[async_trait]
    impl EmbeddingProvider for FixedProvider {
        async fn embed(&self, request: EmbeddingRequest) -> EmbeddingResult<Vec<Vec<f32>>> {
            Ok(request.texts.iter().map(|_| self.0.clone()).collect())
        }
    }

    struct FailingProvider;

    #[async_trait]
    impl EmbeddingProvider for FailingProvider {
        async fn embed(&self, _request: EmbeddingRequest) -> EmbeddingResult<Vec<Vec<f32>>> {
            Err(EmbeddingError::ProviderUnavailable)
        }
    }

    struct TestFactory {
        vector: Vec<f32>,
        fail: bool,
    }

    #[async_trait]
    impl EmbeddingProviderFactory for TestFactory {
        async fn build(
            &self,
            _generation: &SqliteGeneration,
        ) -> AppResult<Arc<dyn EmbeddingProvider>> {
            if self.fail {
                Ok(Arc::new(FailingProvider))
            } else {
                Ok(Arc::new(FixedProvider(self.vector.clone())))
            }
        }
    }

    async fn pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in schema::ALL {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        for statement in schema::WEBHOOK_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("webhook schema applies");
        }
        pool
    }

    /// Generation in `building` state, scan already complete, so `finalize` is
    /// allowed to publish it once the work queue drains.
    async fn seed_generation(pool: &SqlitePool, state: &str, enabled: bool) -> i64 {
        let id: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "rag_generations"(
                 "state","base_url","model","api_key","dimensions","chunk_version","scan_complete")
               VALUES(?,'https://example.invalid/v1','text-embedding-3-small','k',2,1,1)
               RETURNING "id""#,
        )
        .bind(state)
        .fetch_one(pool)
        .await
        .expect("generation inserts");
        // An `active` generation is also the published one: the search path reads
        // `rag_settings.active_generation`, so a state-only fixture would produce
        // an index that exists but can never be queried.
        let active = (state == "active").then_some(id);
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "rag_settings"("id","enabled","active_generation") VALUES(1,?,?)
               ON CONFLICT("id") DO UPDATE SET "enabled"=excluded."enabled",
                                               "active_generation"=excluded."active_generation""#,
        )
        .bind(enabled)
        .bind(active)
        .execute(pool)
        .await
        .expect("settings write");
        id
    }

    async fn insert_note(pool: &SqlitePool, content: &str, revision: i64) -> i64 {
        sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "notes"("content","accountId","isRecycle","revision","createdAt","updatedAt")
               VALUES(?,7,0,?,1000,1000) RETURNING "id""#,
        )
        .bind(content)
        .bind(revision)
        .fetch_one(pool)
        .await
        .expect("note inserts")
    }

    /// Writes the note's work row and job the same way the repository does.
    async fn enqueue(pool: &SqlitePool, generation: i64, note: i64, content: &str, revision: i64) {
        let mut tx = pool.begin().await.expect("begin");
        rag_enqueue::enqueue_note(
            &mut tx,
            &EnqueueRequest {
                generation_id: generation,
                note_id: note,
                revision,
                content,
                is_recycle: false,
                account_id: Some(7),
                model: "text-embedding-3-small",
                dimensions: 2,
                chunk_version: 1,
            },
        )
        .await
        .expect("enqueue");
        tx.commit().await.expect("commit");
    }

    async fn claim(pool: &SqlitePool) -> ClaimedJob {
        SqliteJobQueue::new(pool.clone())
            .claim_next(&[EMBEDDING_UPSERT_JOB.to_owned()], Duration::from_secs(30))
            .await
            .expect("claim")
            .expect("a job is due")
    }

    fn handler(pool: &SqlitePool, vector: Vec<f32>) -> SqliteEmbeddingJobHandler {
        SqliteEmbeddingJobHandler::new(
            pool.clone(),
            Arc::new(TestFactory {
                vector,
                fail: false,
            }),
        )
    }

    async fn embeddings(pool: &SqlitePool) -> Vec<(i64, Vec<u8>)> {
        sqlx::query_as::<Sqlite, (i64, Vec<u8>)>(
            r#"SELECT "note_id","embedding" FROM "note_embeddings" ORDER BY "note_id""#,
        )
        .fetch_all(pool)
        .await
        .expect("embeddings read")
    }

    async fn work_state(pool: &SqlitePool, note: i64) -> (String, Option<String>) {
        sqlx::query_as::<Sqlite, (String, Option<String>)>(
            r#"SELECT "state","last_error" FROM "rag_work" WHERE "note_id"=?"#,
        )
        .bind(note)
        .fetch_one(pool)
        .await
        .expect("work row exists")
    }

    #[tokio::test]
    async fn a_note_write_becomes_a_search_hit() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", true).await;
        let note = insert_note(&pool, "alpha body", 0).await;
        enqueue(&pool, generation, note, "alpha body", 0).await;

        let job = claim(&pool).await;
        handler(&pool, vec![1.0, 0.0])
            .handle(&job)
            .await
            .expect("handler succeeds");

        assert_eq!(work_state(&pool, note).await.0, "done");
        let stored = embeddings(&pool).await;
        assert_eq!(stored.len(), 1);
        assert_eq!(
            blob::decode(&stored[0].1).expect("decodable"),
            vec![1.0, 0.0]
        );

        // The reader written in the previous slice finds it, with distance 0.
        let hits = SqliteRagRepository::new(pool.clone())
            .search_owned(7, generation, &[1.0, 0.0], 10)
            .await
            .expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note_id, note);
        assert_eq!(hits[0].content, "alpha body");
        assert!(hits[0].distance.abs() < 1e-9);
    }

    #[tokio::test]
    async fn a_long_note_is_stored_as_one_vector_per_chunk() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", true).await;
        // 900 characters: 800 + 80 overlap leaves two chunks.
        let body = "a".repeat(900);
        let note = insert_note(&pool, &body, 0).await;
        enqueue(&pool, generation, note, &body, 0).await;

        let job = claim(&pool).await;
        handler(&pool, vec![0.5, 0.5])
            .handle(&job)
            .await
            .expect("handler succeeds");

        let chunks: Vec<i64> = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT length("content") FROM "note_embeddings" WHERE "note_id"=? ORDER BY "chunk_index""#,
        )
        .bind(note)
        .fetch_all(&pool)
        .await
        .expect("chunks");
        assert_eq!(chunks, vec![800, 180]);
        assert_eq!(embeddings(&pool).await.len(), 2);
    }

    #[tokio::test]
    async fn a_stale_payload_is_dropped_instead_of_embedding_the_current_text() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", true).await;
        let note = insert_note(&pool, "already edited", 1).await;
        // Enqueued for revision 0 with the old hash; the note is now at revision 1.
        enqueue(&pool, generation, note, "old text", 0).await;

        let job = claim(&pool).await;
        handler(&pool, vec![1.0, 0.0])
            .handle(&job)
            .await
            .expect("handler succeeds");

        assert!(embeddings(&pool).await.is_empty());
        assert_eq!(work_state(&pool, note).await.0, "pending");
    }

    #[tokio::test]
    async fn a_payload_for_another_model_is_ignored() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", true).await;
        let note = insert_note(&pool, "body", 0).await;
        enqueue(&pool, generation, note, "body", 0).await;
        // The generation was reconfigured after the job was queued.
        sqlx::query::<Sqlite>(r#"UPDATE "rag_generations" SET "model"='other-model' WHERE "id"=?"#)
            .bind(generation)
            .execute(&pool)
            .await
            .expect("reconfigure");

        let job = claim(&pool).await;
        handler(&pool, vec![1.0, 0.0])
            .handle(&job)
            .await
            .expect("handler succeeds");

        assert!(embeddings(&pool).await.is_empty());
        assert_eq!(work_state(&pool, note).await.0, "pending");
    }

    #[tokio::test]
    async fn a_disabled_index_records_the_reason_and_keeps_the_work_pending() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", false).await;
        let note = insert_note(&pool, "body", 0).await;
        enqueue(&pool, generation, note, "body", 0).await;

        let job = claim(&pool).await;
        let error = handler(&pool, vec![1.0, 0.0])
            .handle(&job)
            .await
            .expect_err("disabled embedding is an error, not a silent skip");
        assert!(error.to_string().contains("disabled"));

        assert!(embeddings(&pool).await.is_empty());
        let (state, last_error) = work_state(&pool, note).await;
        assert_eq!(state, "pending");
        assert!(
            last_error.expect("reason recorded").contains("disabled"),
            "the reason must reach the work row"
        );
    }

    #[tokio::test]
    async fn a_provider_failure_on_the_last_attempt_marks_the_work_failed() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "building", true).await;
        let note = insert_note(&pool, "body", 0).await;
        enqueue(&pool, generation, note, "body", 0).await;
        // max_attempts = 1, so the first claim is already the last attempt.
        sqlx::query::<Sqlite>(r#"UPDATE "jobs" SET "max_attempts"=1"#)
            .execute(&pool)
            .await
            .expect("shrink attempts");

        let job = claim(&pool).await;
        let handler = SqliteEmbeddingJobHandler::new(
            pool.clone(),
            Arc::new(TestFactory {
                vector: vec![],
                fail: true,
            }),
        );
        handler.handle(&job).await.expect_err("provider failed");

        assert!(embeddings(&pool).await.is_empty());
        let (state, last_error) = work_state(&pool, note).await;
        assert_eq!(state, "failed");
        assert!(last_error.expect("error recorded").contains("unavailable"));

        // The failure is visible to publication: the generation must not activate.
        let state: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "state" FROM "rag_generations" WHERE "id"=?"#,
        )
        .bind(generation)
        .fetch_one(&pool)
        .await
        .expect("generation state");
        assert_eq!(state, "failed");
    }

    #[tokio::test]
    async fn publication_waits_for_every_note_and_then_publishes() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "building", true).await;
        let first = insert_note(&pool, "first body", 0).await;
        let second = insert_note(&pool, "second body", 0).await;
        enqueue(&pool, generation, first, "first body", 0).await;
        enqueue(&pool, generation, second, "second body", 0).await;

        let handler = handler(&pool, vec![1.0, 0.0]);
        handler
            .handle(&claim(&pool).await)
            .await
            .expect("first job");

        let (state, active): (String, Option<i64>) =
            sqlx::query_as::<Sqlite, (String, Option<i64>)>(
                r#"SELECT g."state", s."active_generation" FROM "rag_generations" g
                 JOIN "rag_settings" s ON s."id"=1 WHERE g."id"=?"#,
            )
            .bind(generation)
            .fetch_one(&pool)
            .await
            .expect("generation row");
        assert_eq!(state, "building");
        assert_eq!(active, None);

        handler
            .handle(&claim(&pool).await)
            .await
            .expect("second job");

        let (state, active): (String, Option<i64>) =
            sqlx::query_as::<Sqlite, (String, Option<i64>)>(
                r#"SELECT g."state", s."active_generation" FROM "rag_generations" g
                 JOIN "rag_settings" s ON s."id"=1 WHERE g."id"=?"#,
            )
            .bind(generation)
            .fetch_one(&pool)
            .await
            .expect("generation row");
        assert_eq!(state, "active");
        assert_eq!(active, Some(generation));
    }

    #[tokio::test]
    async fn a_rebuild_job_scans_notes_into_work_rows() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "building", true).await;
        let note = insert_note(&pool, "alpha body", 0).await;
        // A real rebuild sets the window before queueing the first page; the scan
        // must not walk notes created after it started.
        sqlx::query::<Sqlite>(
            r#"UPDATE "rag_generations" SET "scan_complete"=0,"scan_max_id"=? WHERE "id"=?"#,
        )
        .bind(note)
        .bind(generation)
        .execute(&pool)
        .await
        .expect("scan window");
        sqlx::query::<Sqlite>(r#"INSERT INTO "jobs"("kind","payload") VALUES(?,?)"#)
            .bind(EMBEDDING_REBUILD_JOB)
            .bind(format!(r#"{{"generation_id":{generation},"cursor":0}}"#))
            .execute(&pool)
            .await
            .expect("rebuild job");

        let mut registry = JobHandlerRegistry::new();
        register(&mut registry, Arc::new(handler(&pool, vec![1.0, 0.0]))).expect("register");
        assert!(
            registry
                .supported_kinds()
                .iter()
                .any(|kind| kind == EMBEDDING_REBUILD_JOB)
        );

        worker_tick_with(
            &SqliteJobQueue::new(pool.clone()),
            &SqliteWriteBarrier::new(),
            &registry,
            WorkerConfig::default(),
        )
        .await
        .expect("tick");

        let work: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "rag_work" WHERE "generation_id"=? AND "note_id"=? AND "state"='pending'"#,
        )
        .bind(generation)
        .bind(note)
        .fetch_one(&pool)
        .await
        .expect("work row");
        assert_eq!(work, 1, "the scanned note must be queued for embedding");

        let complete: bool = sqlx::query_scalar::<Sqlite, bool>(
            r#"SELECT "scan_complete" FROM "rag_generations" WHERE "id"=?"#,
        )
        .bind(generation)
        .fetch_one(&pool)
        .await
        .expect("scan_complete");
        assert!(complete, "a short page finishes the scan");
    }

    #[tokio::test]
    async fn drain_once_processes_every_pending_job_and_reports_idle() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", true).await;
        let first = insert_note(&pool, "alpha body", 0).await;
        let second = insert_note(&pool, "beta body", 0).await;
        enqueue(&pool, generation, first, "alpha body", 0).await;
        enqueue(&pool, generation, second, "beta body", 0).await;

        let mut registry = JobHandlerRegistry::new();
        register(&mut registry, Arc::new(handler(&pool, vec![1.0, 0.0]))).expect("register");
        let report = drain_once(
            &SqliteJobQueue::new(pool.clone()),
            &SqliteWriteBarrier::new(),
            &registry,
            WorkerConfig::default(),
            DrainBudget::default(),
        )
        .await
        .expect("drain");

        assert_eq!(report.succeeded, 2);
        assert_eq!(report.processed(), 2);
        assert!(report.idle, "an empty queue ends the drain");
        assert!(!report.budget_exhausted);
    }

    #[tokio::test]
    async fn drain_once_stops_at_its_budget_and_says_so() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", true).await;
        let first = insert_note(&pool, "alpha body", 0).await;
        let second = insert_note(&pool, "beta body", 0).await;
        enqueue(&pool, generation, first, "alpha body", 0).await;
        enqueue(&pool, generation, second, "beta body", 0).await;

        let mut registry = JobHandlerRegistry::new();
        register(&mut registry, Arc::new(handler(&pool, vec![1.0, 0.0]))).expect("register");
        let report = drain_once(
            &SqliteJobQueue::new(pool.clone()),
            &SqliteWriteBarrier::new(),
            &registry,
            WorkerConfig::default(),
            DrainBudget {
                max_jobs: 1,
                ..DrainBudget::default()
            },
        )
        .await
        .expect("drain");

        assert_eq!(report.processed(), 1);
        assert!(report.budget_exhausted);
        assert!(
            !report.idle,
            "a budget stop must not be reported as an empty queue"
        );

        let pending: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "jobs" WHERE "state"='pending'"#,
        )
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(pending, 1, "the remaining job must still be claimable");
    }

    #[tokio::test]
    async fn the_shared_worker_policy_drives_the_sqlite_handler() {
        let pool = pool().await;
        let generation = seed_generation(&pool, "active", true).await;
        let note = insert_note(&pool, "alpha body", 0).await;
        enqueue(&pool, generation, note, "alpha body", 0).await;

        let mut registry = JobHandlerRegistry::new();
        register(&mut registry, Arc::new(handler(&pool, vec![1.0, 0.0]))).expect("register");

        let tick = worker_tick_with(
            &SqliteJobQueue::new(pool.clone()),
            &SqliteWriteBarrier::new(),
            &registry,
            WorkerConfig::default(),
        )
        .await
        .expect("tick");
        assert!(matches!(tick, crate::worker::WorkerTick::Succeeded(_)));
        assert_eq!(work_state(&pool, note).await.0, "done");
        let state: String =
            sqlx::query_scalar::<Sqlite, String>(r#"SELECT "state" FROM "jobs" LIMIT 1"#)
                .fetch_one(&pool)
                .await
                .expect("job state");
        assert_eq!(state, "succeeded");

        // Nothing left to do.
        assert!(queue_empty(&pool).await);
        let idle = worker_tick_with(
            &SqliteJobQueue::new(pool.clone()),
            &SqliteWriteBarrier::new(),
            &registry,
            WorkerConfig::default(),
        )
        .await
        .expect("tick");
        assert!(matches!(idle, crate::worker::WorkerTick::Idle));
    }

    async fn queue_empty(pool: &SqlitePool) -> bool {
        let pending: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "jobs" WHERE "state" IN ('pending','running')"#,
        )
        .fetch_one(pool)
        .await
        .expect("count");
        pending == 0
    }

    #[tokio::test]
    async fn content_cannot_change_without_a_revision_bump() {
        let pool = pool().await;
        let note = insert_note(&pool, "original", 3).await;

        // A legitimate edit moves the revision.
        sqlx::query::<Sqlite>(
            r#"UPDATE "notes" SET "content"='edited', "revision"=4 WHERE "id"=?"#,
        )
        .bind(note)
        .execute(&pool)
        .await
        .expect("revision bump is allowed");

        // Reusing the revision would leave the stored vector looking current.
        let error = sqlx::query::<Sqlite>(
            r#"UPDATE "notes" SET "content"='silently changed' WHERE "id"=?"#,
        )
        .bind(note)
        .execute(&pool)
        .await
        .expect_err("the trigger must refuse this");
        assert!(
            error
                .to_string()
                .contains("note content changed without a revision bump"),
            "unexpected error: {error}"
        );
    }
}
