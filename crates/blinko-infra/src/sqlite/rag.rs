//! SQLite implementation of [`RagRepository`].
//!
//! PostgreSQL pushes the whole job into one statement: SQL filters the candidates
//! and `ORDER BY (embedding <=> $1)` sorts them through an HNSW index. SQLite has
//! no vector type and no distance operator, so the work splits:
//!
//! 1. SQL applies *the same* filters as the PostgreSQL query - active generation,
//!    generation enabled, ownership, not recycled, revision match;
//! 2. Rust computes exact cosine distance for the survivors, drops the ones whose
//!    stored hash no longer matches the note content, and keeps the best `limit`
//!    ordered by `(distance, note_id, chunk_index)` - the same ordering the
//!    PostgreSQL query asks for.
//!
//! The ordering key matters: returning a different tie-break order would make the
//! two backends answer differently for equal scores, which is exactly the kind of
//! divergence the contract tests exist to catch.
//!
//! This is exact rather than approximate, so it cannot miss a neighbour the way an
//! ANN index can; the cost is a linear scan of the account's candidates, which is
//! the documented ceiling for the local-backend use case.

use async_trait::async_trait;
use blinko_core::{AppError, AppResult, domain::rag::RagSource, ports::rag::RagRepository};
use md5::{Digest, Md5};
use sqlx::{Row, SqlitePool};

use super::blob;
use crate::rag::config::Generation;

#[derive(Clone, Debug)]
pub struct SqliteRagRepository {
    pub pool: SqlitePool,
}

impl SqliteRagRepository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite rag", error.to_string())
}

/// `md5` exists in PostgreSQL, not in SQLite, so the freshness check moves here.
/// It must stay md5 to match the hashes already stored by the write path.
fn md5_hex(content: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}

/// Embeddings are stored as little-endian `f32` bytes rather than JSON: half the
/// size and no parse step on a path that runs per candidate. The codec itself is
/// shared with the writer in `sqlite::rag_jobs` - see `sqlite::blob`.
fn decode_embedding(bytes: &[u8]) -> Option<Vec<f32>> {
    blob::decode(bytes)
}

/// Cosine distance, matching pgvector's `<=>` (1 - cosine similarity), including
/// its behaviour for degenerate vectors: a zero-magnitude vector has no defined
/// angle, so the row is treated as unusable instead of scoring 1.0.
fn cosine_distance(query: &[f32], candidate: &[f32]) -> Option<f64> {
    if query.is_empty() || query.len() != candidate.len() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut query_norm = 0.0_f64;
    let mut candidate_norm = 0.0_f64;
    for (left, right) in query.iter().zip(candidate) {
        let left = f64::from(*left);
        let right = f64::from(*right);
        dot += left * right;
        query_norm += left * left;
        candidate_norm += right * right;
    }
    if query_norm == 0.0 || candidate_norm == 0.0 {
        return None;
    }
    Some(1.0 - dot / (query_norm.sqrt() * candidate_norm.sqrt()))
}

#[async_trait]
impl RagRepository for SqliteRagRepository {
    async fn search_owned(
        &self,
        account_id: i64,
        generation_id: i64,
        vector: &[f32],
        limit: usize,
    ) -> AppResult<Vec<RagSource>> {
        if vector.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        // Same predicates as the PostgreSQL statement, minus the distance term.
        let rows = sqlx::query::<sqlx::Sqlite>(
            r#"SELECT e."note_id"  AS note_id,
                      e."chunk_index" AS chunk_index,
                      e."content"    AS chunk_content,
                      e."content_hash" AS content_hash,
                      e."embedding"  AS embedding,
                      n."content"    AS note_content
                 FROM "note_embeddings" e
                 JOIN "notes" n ON n."id" = e."note_id"
                 JOIN "rag_settings" s ON s."id" = 1
                                      AND s."enabled"
                                      AND s."active_generation" = e."generation_id"
                WHERE e."generation_id" = ?
                  AND n."accountId" = ?
                  AND n."isRecycle" = 0
                  AND e."revision" = n."revision""#,
        )
        .bind(generation_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        let mut scored: Vec<(f64, i64, i32, String)> = Vec::with_capacity(rows.len());
        for row in rows {
            let note_id: i64 = row.try_get("note_id").map_err(db)?;
            let chunk_index: i32 = row.try_get("chunk_index").map_err(db)?;
            let chunk_content: String = row.try_get("chunk_content").map_err(db)?;
            let content_hash: String = row.try_get("content_hash").map_err(db)?;
            let note_content: String = row.try_get("note_content").map_err(db)?;
            let embedding: Vec<u8> = row.try_get("embedding").map_err(db)?;

            // Stale embeddings are dropped here instead of in SQL, because the
            // hash has to be computed in Rust on this backend.
            if md5_hex(&note_content) != content_hash {
                continue;
            }
            let Some(candidate) = decode_embedding(&embedding) else {
                continue;
            };
            let Some(distance) = cosine_distance(vector, &candidate) else {
                continue;
            };
            scored.push((distance, note_id, chunk_index, chunk_content));
        }

        // `total_cmp` keeps NaN out of the ordering; such rows cannot occur because
        // degenerate vectors are filtered above, but sorting must never panic.
        scored.sort_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        scored.truncate(limit);

        Ok(scored
            .into_iter()
            .map(|(distance, note_id, chunk_index, content)| RagSource {
                note_id,
                chunk_index,
                content,
                distance,
            })
            .collect())
    }
}

/// The generation new work should embed into, mirroring PostgreSQL's `active`.
///
/// Same two failures in the same order: embedding disabled, then "no index built".
/// The messages are user-facing in the query route, so they must not drift.
pub async fn active(pool: &SqlitePool) -> AppResult<Generation> {
    // A fresh database has no `rag_settings` row, and that is "disabled", not a
    // storage failure. PostgreSQL seeds the row in a migration, so a `fetch_one`
    // here would answer 503 "no rows returned" where PostgreSQL answers 503
    // "embedding is disabled" - the two engines must say the same thing.
    let (enabled, id): (bool, Option<i64>) =
        sqlx::query_as("SELECT enabled, active_generation FROM rag_settings WHERE id=1")
            .fetch_optional(pool)
            .await
            .map_err(db)?
            .unwrap_or((false, None));
    if !enabled {
        return Err(AppError::unavailable("RAG", "embedding is disabled"));
    }
    generation(
        pool,
        id.ok_or_else(|| AppError::unavailable("RAG", "build an embedding index first"))?,
    )
    .await
}

/// One generation row by id, with the columns the embedding handler reads.
pub async fn generation(pool: &SqlitePool, id: i64) -> AppResult<Generation> {
    sqlx::query_as::<_, Generation>(
        r#"SELECT id, state, protocol, base_url, model, api_key, dimensions, timeout_ms,
                  chunk_version, scan_cursor, scan_max_id, scan_complete
           FROM rag_generations WHERE id=?1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in crate::sqlite::schema::RAG_SLICE {
            sqlx::query::<sqlx::Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        pool
    }

    fn encode(values: &[f32]) -> Vec<u8> {
        blob::encode(values)
    }

    async fn insert_note(
        pool: &SqlitePool,
        id: i64,
        owner: i64,
        content: &str,
        recycled: i64,
        revision: i64,
    ) {
        sqlx::query::<sqlx::Sqlite>(
            r#"INSERT INTO "notes"("id","content","accountId","isRecycle","revision")
               VALUES(?,?,?,?,?)"#,
        )
        .bind(id)
        .bind(content)
        .bind(owner)
        .bind(recycled)
        .bind(revision)
        .execute(pool)
        .await
        .expect("note inserts");
    }

    async fn insert_chunk(
        pool: &SqlitePool,
        generation: i64,
        note_id: i64,
        chunk_index: i64,
        revision: i64,
        content: &str,
        embedding: &[f32],
    ) {
        // The hash is the md5 of the note body by construction; the stale-hash case
        // is produced by updating the column afterwards.
        let note_content: String = sqlx::query_scalar::<sqlx::Sqlite, String>(
            r#"SELECT "content" FROM "notes" WHERE "id"=?"#,
        )
        .bind(note_id)
        .fetch_one(pool)
        .await
        .expect("note exists");
        sqlx::query::<sqlx::Sqlite>(
            r#"INSERT INTO "note_embeddings"(
                 "generation_id","note_id","chunk_index","revision",
                 "content_hash","content","dimensions","embedding")
               VALUES(?,?,?,?,?,?,?,?)"#,
        )
        .bind(generation)
        .bind(note_id)
        .bind(chunk_index)
        .bind(revision)
        .bind(md5_hex(&note_content))
        .bind(content)
        .bind(embedding.len() as i64)
        .bind(encode(embedding))
        .execute(pool)
        .await
        .expect("chunk inserts");
    }

    async fn rewrite_hash(pool: &SqlitePool, generation: i64, note_id: i64, hash: &str) {
        sqlx::query::<sqlx::Sqlite>(
            r#"UPDATE "note_embeddings" SET "content_hash"=?
                WHERE "generation_id"=? AND "note_id"=?"#,
        )
        .bind(hash)
        .bind(generation)
        .bind(note_id)
        .execute(pool)
        .await
        .expect("hash rewrites");
    }

    async fn set_active_generation(pool: &SqlitePool, generation: i64, enabled: i64) {
        sqlx::query::<sqlx::Sqlite>(
            r#"INSERT INTO "rag_settings"("id","enabled","active_generation") VALUES(1,?,?)
               ON CONFLICT("id") DO UPDATE SET "enabled"=excluded."enabled",
                                               "active_generation"=excluded."active_generation""#,
        )
        .bind(enabled)
        .bind(generation)
        .execute(pool)
        .await
        .expect("settings write");
    }

    #[tokio::test]
    async fn orders_by_cosine_distance_then_citation() {
        let pool = pool().await;
        set_active_generation(&pool, 1, 1).await;
        insert_note(&pool, 10, 7, "alpha body", 0, 1).await;
        insert_chunk(&pool, 1, 10, 0, 1, "near", &[1.0, 0.0]).await;
        insert_chunk(&pool, 1, 10, 1, 1, "far", &[0.0, 1.0]).await;

        let repo = SqliteRagRepository::new(pool);
        let hits = repo
            .search_owned(7, 1, &[1.0, 0.0], 10)
            .await
            .expect("search succeeds");

        assert_eq!(hits.len(), 2);
        // Identical direction is distance 0; orthogonal is distance 1.
        assert_eq!(hits[0].chunk_index, 0);
        assert!(hits[0].distance.abs() < 1e-9, "got {}", hits[0].distance);
        assert_eq!(hits[1].chunk_index, 1);
        assert!(
            (hits[1].distance - 1.0).abs() < 1e-9,
            "got {}",
            hits[1].distance
        );
    }

    #[tokio::test]
    async fn respects_limit_and_is_deterministic_on_ties() {
        let pool = pool().await;
        set_active_generation(&pool, 1, 1).await;
        insert_note(&pool, 10, 7, "body", 0, 1).await;
        insert_note(&pool, 11, 7, "body two", 0, 1).await;
        insert_chunk(&pool, 1, 11, 0, 1, "tie-b", &[1.0, 0.0]).await;
        insert_chunk(&pool, 1, 10, 0, 1, "tie-a", &[1.0, 0.0]).await;

        let repo = SqliteRagRepository::new(pool);
        let hits = repo
            .search_owned(7, 1, &[1.0, 0.0], 1)
            .await
            .expect("search");

        assert_eq!(hits.len(), 1);
        // Equal distances must fall back to note id, exactly as the PG query does.
        assert_eq!(hits[0].note_id, 10);
    }

    #[tokio::test]
    async fn excludes_other_accounts_recycled_notes_and_other_generations() {
        let pool = pool().await;
        set_active_generation(&pool, 1, 1).await;
        insert_note(&pool, 10, 7, "mine", 0, 1).await;
        insert_note(&pool, 11, 8, "theirs", 0, 1).await;
        insert_note(&pool, 12, 7, "recycled", 1, 1).await;

        insert_chunk(&pool, 1, 10, 0, 1, "mine", &[1.0, 0.0]).await;
        insert_chunk(&pool, 1, 11, 0, 1, "theirs", &[1.0, 0.0]).await;
        insert_chunk(&pool, 1, 12, 0, 1, "recycled", &[1.0, 0.0]).await;
        insert_chunk(&pool, 2, 10, 0, 1, "old gen", &[1.0, 0.0]).await;

        let repo = SqliteRagRepository::new(pool);
        let hits = repo
            .search_owned(7, 1, &[1.0, 0.0], 10)
            .await
            .expect("search");

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note_id, 10);
        assert_eq!(hits[0].content, "mine");
    }

    #[tokio::test]
    async fn disabled_rag_returns_nothing() {
        let pool = pool().await;
        set_active_generation(&pool, 1, 0).await;
        insert_note(&pool, 10, 7, "body", 0, 1).await;
        insert_chunk(&pool, 1, 10, 0, 1, "body", &[1.0, 0.0]).await;

        let repo = SqliteRagRepository::new(pool);
        assert!(
            repo.search_owned(7, 1, &[1.0, 0.0], 10)
                .await
                .expect("search")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn drops_embeddings_whose_content_changed() {
        let pool = pool().await;
        set_active_generation(&pool, 1, 1).await;
        insert_note(&pool, 10, 7, "edited after embedding", 0, 1).await;
        // Stored hash belongs to the pre-edit content, so the row is stale.
        insert_chunk(&pool, 1, 10, 0, 1, "old text", &[1.0, 0.0]).await;
        rewrite_hash(&pool, 1, 10, &md5_hex("old text")).await;

        let repo = SqliteRagRepository::new(pool);
        assert!(
            repo.search_owned(7, 1, &[1.0, 0.0], 10)
                .await
                .expect("search")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn drops_revision_mismatch_and_degenerate_vectors() {
        let pool = pool().await;
        set_active_generation(&pool, 1, 1).await;
        insert_note(&pool, 10, 7, "body", 0, 5).await;
        // Stored revision 4 no longer matches note revision 5.
        insert_chunk(&pool, 1, 10, 0, 4, "old rev", &[1.0, 0.0]).await;
        // Zero-magnitude embedding has no defined angle and must not score 1.0.
        insert_chunk(&pool, 1, 10, 1, 5, "zero", &[0.0, 0.0]).await;

        let repo = SqliteRagRepository::new(pool);
        assert!(
            repo.search_owned(7, 1, &[1.0, 0.0], 10)
                .await
                .expect("search")
                .is_empty()
        );
    }

    #[test]
    fn cosine_matches_pgvector_semantics() {
        assert!((cosine_distance(&[1.0, 0.0], &[1.0, 0.0]).expect("defined") - 0.0).abs() < 1e-9);
        assert!((cosine_distance(&[1.0, 0.0], &[-1.0, 0.0]).expect("defined") - 2.0).abs() < 1e-9);
        assert!((cosine_distance(&[1.0, 1.0], &[2.0, 2.0]).expect("defined") - 0.0).abs() < 1e-9);
        assert!(cosine_distance(&[0.0, 0.0], &[1.0, 0.0]).is_none());
        assert!(cosine_distance(&[1.0], &[1.0, 0.0]).is_none());
    }
}
