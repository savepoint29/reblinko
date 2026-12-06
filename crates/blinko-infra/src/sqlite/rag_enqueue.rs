//! Embedding enqueue for the SQLite backend.
//!
//! PostgreSQL does this in a trigger function (`rag_enqueue_for_generation`):
//! whenever a note is written, the database itself inserts the `rag_work` row and
//! the `embedding.upsert` job. SQLite has no plpgsql, so that invariant has to live
//! in the write path instead - which is exactly the risk flagged in
//! `docs/architecture/SQLITE_DIALECT.md` §3.4: if this is forgotten or drifts, the
//! backend keeps working while silently accumulating stale vectors.
//!
//! Because the database can no longer enforce it, the behaviour is pinned by tests
//! that mirror the trigger's conditions one by one.

use blinko_core::{AppError, AppResult};
use md5::{Digest, Md5};
use sqlx::Sqlite;

/// One note write that may need an embedding.
///
/// Bundled into a struct rather than passed as nine arguments so the call sites
/// read as data, and because the trigger's parameters are exactly this set.
pub struct EnqueueRequest<'a> {
    pub generation_id: i64,
    pub note_id: i64,
    pub revision: i64,
    pub content: &'a str,
    pub is_recycle: bool,
    pub account_id: Option<i64>,
    pub model: &'a str,
    pub dimensions: i64,
    pub chunk_version: i64,
}

/// What the enqueue actually did, so callers and tests can distinguish
/// "skipped because the note is not eligible" from "enqueued".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// Note is eligible; a work row and (idempotently) a job were written.
    Enqueued,
    /// Recycled note, no owner, or blank content - the trigger would have returned.
    Skipped,
}

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite rag enqueue", error.to_string())
}

fn md5_hex(content: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}

/// Mirrors `rag_enqueue_for_generation`.
///
/// Must run inside the caller's transaction: the note row, its `rag_work` entry and
/// its job are all-or-nothing, the same guarantee the trigger gave.
pub async fn enqueue_note(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    request: &EnqueueRequest<'_>,
) -> AppResult<EnqueueOutcome> {
    // Same guard as the trigger: recycled notes, ownerless notes and blank content
    // are not embedded.
    if request.is_recycle || request.account_id.is_none() || request.content.trim().is_empty() {
        return Ok(EnqueueOutcome::Skipped);
    }

    let hash = md5_hex(request.content);

    sqlx::query::<Sqlite>(
        r#"INSERT INTO "rag_work"("generation_id","note_id","revision","content_hash","state","last_error")
           VALUES(?,?,?,?,'pending',NULL)
           ON CONFLICT("generation_id","note_id") DO UPDATE SET
             "revision"=excluded."revision",
             "content_hash"=excluded."content_hash",
             "state"='pending',
             "last_error"=NULL
           WHERE "rag_work"."revision" < excluded."revision""#,
    )
    .bind(request.generation_id)
    .bind(request.note_id)
    .bind(request.revision)
    .bind(&hash)
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    let payload = serde_json::json!({
        "generation_id": request.generation_id,
        "note_id": request.note_id,
        "revision": request.revision,
        "content_hash": hash,
        "model": request.model,
        "dimensions": request.dimensions,
        "chunk_version": request.chunk_version,
    })
    .to_string();
    let idempotency_key = format!(
        "rag:note:{}:{}:{}",
        request.generation_id, request.note_id, request.revision
    );

    // `ON CONFLICT DO NOTHING` without a target: it must tolerate the idempotency
    // key colliding, and taking a bare target here would stop covering any future
    // unique constraint the table gains.
    sqlx::query::<Sqlite>(
        r#"INSERT INTO "jobs"("kind","payload","payload_version","idempotency_key")
           VALUES('embedding.upsert',?,1,?)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(payload)
    .bind(idempotency_key)
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    Ok(EnqueueOutcome::Enqueued)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in crate::sqlite::schema::RAG_ENQUEUE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        pool
    }

    fn request<'a>(content: &'a str) -> EnqueueRequest<'a> {
        EnqueueRequest {
            generation_id: 1,
            note_id: 42,
            revision: 3,
            content,
            is_recycle: false,
            account_id: Some(7),
            model: "text-embedding-3-small",
            dimensions: 1536,
            chunk_version: 1,
        }
    }

    async fn counts(pool: &sqlx::SqlitePool) -> (i64, i64) {
        let work: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "rag_work""#)
            .fetch_one(pool)
            .await
            .expect("count work");
        let jobs: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "jobs""#)
            .fetch_one(pool)
            .await
            .expect("count jobs");
        (work, jobs)
    }

    async fn run(pool: &sqlx::SqlitePool, request: &EnqueueRequest<'_>) -> EnqueueOutcome {
        let mut tx = pool.begin().await.expect("begin");
        let outcome = enqueue_note(&mut tx, request).await.expect("enqueue");
        tx.commit().await.expect("commit");
        outcome
    }

    #[tokio::test]
    async fn enqueues_work_and_job_for_an_eligible_note() {
        let pool = pool().await;
        let outcome = run(&pool, &request("hello world")).await;

        assert_eq!(outcome, EnqueueOutcome::Enqueued);
        assert_eq!(counts(&pool).await, (1, 1));

        let payload: String =
            sqlx::query_scalar::<Sqlite, String>(r#"SELECT "payload" FROM "jobs""#)
                .fetch_one(&pool)
                .await
                .expect("payload");
        let parsed: serde_json::Value = serde_json::from_str(&payload).expect("payload is JSON");
        assert_eq!(parsed["note_id"], 42);
        assert_eq!(parsed["revision"], 3);
        assert_eq!(parsed["content_hash"], md5_hex("hello world"));
        assert_eq!(parsed["model"], "text-embedding-3-small");
    }

    #[tokio::test]
    async fn skips_recycled_ownerless_and_blank_notes() {
        let pool = pool().await;

        let mut recycled = request("body");
        recycled.is_recycle = true;
        assert_eq!(run(&pool, &recycled).await, EnqueueOutcome::Skipped);

        let mut ownerless = request("body");
        ownerless.account_id = None;
        assert_eq!(run(&pool, &ownerless).await, EnqueueOutcome::Skipped);

        // Whitespace-only content counts as blank, matching `btrim(content)`.
        assert_eq!(
            run(&pool, &request("   \n\t ")).await,
            EnqueueOutcome::Skipped
        );
        assert_eq!(run(&pool, &request("")).await, EnqueueOutcome::Skipped);

        assert_eq!(counts(&pool).await, (0, 0));
    }

    #[tokio::test]
    async fn replaying_the_same_revision_is_idempotent() {
        let pool = pool().await;
        run(&pool, &request("body")).await;
        run(&pool, &request("body")).await;

        // One work row (upsert) and one job (idempotency key), not two of either.
        assert_eq!(counts(&pool).await, (1, 1));
    }

    #[tokio::test]
    async fn a_newer_revision_requeues_and_creates_a_second_job() {
        let pool = pool().await;
        run(&pool, &request("body")).await;

        let mut newer = request("body");
        newer.revision = 4;
        run(&pool, &newer).await;

        assert_eq!(counts(&pool).await, (1, 2));
        let revision: i64 =
            sqlx::query_scalar::<Sqlite, i64>(r#"SELECT "revision" FROM "rag_work""#)
                .fetch_one(&pool)
                .await
                .expect("revision");
        assert_eq!(revision, 4);
    }

    #[tokio::test]
    async fn an_older_revision_does_not_downgrade_work() {
        let pool = pool().await;
        let mut newer = request("body");
        newer.revision = 5;
        run(&pool, &newer).await;

        let mut older = request("stale body");
        older.revision = 2;
        run(&pool, &older).await;

        // `WHERE rag_work.revision < excluded.revision` must keep revision 5.
        let (revision, hash): (i64, String) = sqlx::query_as::<Sqlite, (i64, String)>(
            r#"SELECT "revision","content_hash" FROM "rag_work""#,
        )
        .fetch_one(&pool)
        .await
        .expect("work row");
        assert_eq!(revision, 5);
        assert_eq!(hash, md5_hex("body"));
    }
}
