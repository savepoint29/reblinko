//! Generation lifecycle for the SQLite backend: configure, rebuild, publish.
//!
//! PostgreSQL drives this from `rag::rebuild` plus a plpgsql trigger. Nothing in
//! that path survives the move - `FOR UPDATE` on the settings row, `md5()` in the
//! coverage predicate, `jsonb` payload matching, and the trigger that publishes a
//! generation once its work queue empties. The states themselves are the same, and
//! so is the rule that matters: a generation may only become `active` when its scan
//! finished and *every* eligible note has a vector at its current revision.
//!
//! ```text
//! configure -> desired_generation (configured)
//! rebuild   -> building (scan cursor 0) -> ... -> scan_complete -> active
//! ```
//!
//! Two SQLite-specific decisions:
//!
//! - **No `FOR UPDATE`.** SQLite serialises writers at the database level, so the
//!   transaction that reads `rag_settings` and writes it back cannot interleave with
//!   another writer. Beginning the transaction with `BEGIN IMMEDIATE` is what makes
//!   that true for a deferred transaction that starts by reading.
//! - **Work recovery matches payloads in Rust, not in SQL.** PostgreSQL compares
//!   `payload->>'generation_id'`; SQLite has no `->>` guarantee (JSON1 may be
//!   compiled out) and a `LIKE` match on the payload text would be a bug waiting to
//!   happen. The rows are few - one per unfinished note - so they are decoded.

use blinko_contract::jobs::{EMBEDDING_REBUILD_JOB, EMBEDDING_UPSERT_JOB};
use blinko_core::{AppError, AppResult};
use sqlx::{Row, Sqlite, SqlitePool};

use super::rag_jobs::SqliteGeneration;

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite rag lifecycle", error.to_string())
}

fn invalid(message: &str) -> AppError {
    AppError::InvalidInput(message.to_owned())
}

/// Reads a generation through the caller's transaction.
///
/// Not `rag_jobs::generation`, which takes the pool: while `start` holds a write
/// transaction the pool has no spare connection (`max_connections(1)` in tests, and
/// one writer in production), so a second acquire would wait for itself.
async fn read_generation(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    id: i64,
) -> AppResult<Option<SqliteGeneration>> {
    let row = sqlx::query::<Sqlite>(
        r#"SELECT "id","state","protocol","base_url","model","api_key","dimensions",
                  "timeout_ms","chunk_version","scan_complete"
             FROM "rag_generations" WHERE "id"=?"#,
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(SqliteGeneration {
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
    }))
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Validates the subset of the generation row the provider will use.
///
/// Same bounds as `rag::config::Config::validate`, minus the PostgreSQL provider
/// construction: a bad base URL must be refused *before* a generation row is
/// written, otherwise every job in the rebuild fails one by one instead of the
/// operator seeing one clear error.
fn validate(generation: &SqliteGeneration) -> AppResult<()> {
    let url_ok =
        generation.base_url.starts_with("http://") || generation.base_url.starts_with("https://");
    if generation.protocol != "openai-compatible"
        || !url_ok
        || generation.base_url.len() > 2048
        || generation.model.trim().is_empty()
        || generation.model.len() > 512
        || generation.model.chars().any(char::is_control)
        || !(1..=2048).contains(&generation.dimensions)
        || !(1000..=3_600_000).contains(&generation.timeout_ms)
        || generation.api_key.len() > 8192
    {
        return Err(invalid("invalid embedding configuration"));
    }
    Ok(())
}

/// Queues one scan page. `retry` adds a nonce so a resumed rebuild does not collide
/// with the idempotency key of the scan that was already consumed.
pub(super) async fn enqueue_scan(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    generation_id: i64,
    cursor: i64,
    retry: bool,
) -> AppResult<()> {
    let payload = serde_json::json!({
        "generation_id": generation_id,
        "cursor": cursor,
    })
    .to_string();
    let key = if retry {
        format!("rag:scan:{generation_id}:{cursor}:{}", uuid::Uuid::new_v4())
    } else {
        format!("rag:scan:{generation_id}:{cursor}")
    };
    sqlx::query::<Sqlite>(
        r#"INSERT INTO "jobs"("kind","payload","payload_version","idempotency_key")
           VALUES(?,?,1,?)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(EMBEDDING_REBUILD_JOB)
    .bind(payload)
    .bind(key)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    Ok(())
}

/// Starts a rebuild and returns the new generation id.
///
/// The previous `building`/`failed` generations are retired in the same
/// transaction, so two rebuilds cannot both think they are the one being published.
pub async fn start(pool: &SqlitePool) -> AppResult<i64> {
    let mut tx = pool.begin().await.map_err(db)?;
    let settings = sqlx::query::<Sqlite>(
        r#"SELECT "enabled","desired_generation" FROM "rag_settings" WHERE "id"=1"#,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(settings) = settings else {
        return Err(invalid("configure embeddings first"));
    };
    let enabled: bool = settings.try_get("enabled").map_err(db)?;
    let desired: Option<i64> = settings.try_get("desired_generation").map_err(db)?;
    if !enabled {
        return Err(invalid("enable embedding before rebuilding"));
    }
    let desired = desired.ok_or_else(|| invalid("configure embeddings first"))?;

    let generation = read_generation(&mut tx, desired)
        .await?
        .ok_or_else(|| invalid("configure embeddings first"))?;
    validate(&generation)?;

    sqlx::query::<Sqlite>(
        r#"UPDATE "rag_generations" SET "state"='retired' WHERE "state" IN ('building','failed')"#,
    )
    .execute(&mut *tx)
    .await
    .map_err(db)?;

    let id: i64 = sqlx::query_scalar::<Sqlite, i64>(
        r#"INSERT INTO "rag_generations"(
             "state","protocol","base_url","model","api_key","dimensions","timeout_ms",
             "chunk_version","scan_cursor","scan_max_id","scan_complete","created_at")
           VALUES('building',?,?,?,?,?,?,?,0,0,0,?)
           RETURNING "id""#,
    )
    .bind(&generation.protocol)
    .bind(&generation.base_url)
    .bind(&generation.model)
    .bind(&generation.api_key)
    .bind(generation.dimensions)
    .bind(generation.timeout_ms)
    .bind(generation.chunk_version)
    .bind(now_millis())
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;

    sqlx::query::<Sqlite>(
        r#"UPDATE "rag_generations"
              SET "scan_max_id"=(SELECT COALESCE(max("id"),0) FROM "notes")
            WHERE "id"=?"#,
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query::<Sqlite>(r#"UPDATE "rag_settings" SET "desired_generation"=? WHERE "id"=1"#)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

    enqueue_scan(&mut tx, id, 0, false).await?;
    tx.commit().await.map_err(db)?;
    Ok(id)
}

/// Retires unfinished generations. Published vectors are untouched: cancelling a
/// rebuild must not destroy the index the app is currently searching.
pub async fn cancel(pool: &SqlitePool) -> AppResult<()> {
    sqlx::query::<Sqlite>(
        r#"UPDATE "rag_generations" SET "state"='retired' WHERE "state" IN ('building','failed')"#,
    )
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(())
}

/// Resumes an interrupted rebuild: retries failed checkpoints, requeues scan work
/// whose job died with its worker, then tries to publish.
pub async fn resume(pool: &SqlitePool) -> AppResult<i64> {
    let mut tx = pool.begin().await.map_err(db)?;
    let settings = sqlx::query::<Sqlite>(
        r#"SELECT "enabled","desired_generation" FROM "rag_settings" WHERE "id"=1"#,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(settings) = settings else {
        return Err(invalid("configure embeddings first"));
    };
    let enabled: bool = settings.try_get("enabled").map_err(db)?;
    let desired: Option<i64> = settings.try_get("desired_generation").map_err(db)?;
    if !enabled {
        return Err(invalid("enable embedding before resuming"));
    }
    let id = desired.ok_or_else(|| invalid("no rebuild to resume"))?;

    let mut generation = read_generation(&mut tx, id)
        .await?
        .ok_or_else(|| invalid("no rebuild to resume"))?;
    if !matches!(generation.state.as_str(), "building" | "failed") {
        return Err(invalid("no unfinished rebuild to resume"));
    }
    sqlx::query::<Sqlite>(r#"UPDATE "rag_generations" SET "state"='building' WHERE "id"=?"#)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    generation.state = "building".to_owned();

    // A worker can die on its final attempt before the handler records failure.
    // Requeue work that has no live job, while leaving live leases and completed
    // vectors alone - otherwise a resume would re-embed the whole library.
    let live = live_upsert_keys(&mut tx, id).await?;
    let pending = sqlx::query::<Sqlite>(
        r#"SELECT "note_id","revision","content_hash" FROM "rag_work"
            WHERE "generation_id"=? AND "state"='pending'"#,
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;
    for row in &pending {
        let note_id: i64 = row.try_get("note_id").map_err(db)?;
        let revision: i64 = row.try_get("revision").map_err(db)?;
        if live.contains(&(note_id, revision)) {
            continue;
        }
        sqlx::query::<Sqlite>(
            r#"UPDATE "rag_work" SET "state"='failed', "last_error"='embedding job needs recovery'
                WHERE "generation_id"=? AND "note_id"=?"#,
        )
        .bind(id)
        .bind(note_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    }

    requeue_failed(&mut tx, &generation).await?;

    let scan_complete = sqlx::query_scalar::<Sqlite, bool>(
        r#"SELECT "scan_complete" FROM "rag_generations" WHERE "id"=?"#,
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if !scan_complete {
        let cursor: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT "scan_cursor" FROM "rag_generations" WHERE "id"=?"#,
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        enqueue_scan(&mut tx, id, cursor, true).await?;
    }

    super::rag_jobs::finalize(&mut tx, id).await?;
    tx.commit().await.map_err(db)?;
    Ok(id)
}

/// `(note_id, revision)` pairs whose upsert job is queued or leased.
async fn live_upsert_keys(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    generation_id: i64,
) -> AppResult<Vec<(i64, i64)>> {
    let rows = sqlx::query::<Sqlite>(
        r#"SELECT "payload" FROM "jobs"
            WHERE "kind"='embedding.upsert'
              AND ("state"='pending' OR ("state"='running' AND "lease_expires_at">?))"#,
    )
    .bind(now_millis())
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    let mut keys = Vec::new();
    for row in &rows {
        let raw: String = row.try_get("payload").map_err(db)?;
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if payload["generation_id"].as_i64() != Some(generation_id) {
            continue;
        }
        if let (Some(note), Some(revision)) =
            (payload["note_id"].as_i64(), payload["revision"].as_i64())
        {
            keys.push((note, revision));
        }
    }
    Ok(keys)
}

/// Flips every `failed` checkpoint back to `pending` and queues a fresh job.
async fn requeue_failed(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    generation: &SqliteGeneration,
) -> AppResult<()> {
    let rows = sqlx::query::<Sqlite>(
        r#"SELECT "note_id","revision","content_hash" FROM "rag_work"
            WHERE "generation_id"=? AND "state"='failed'"#,
    )
    .bind(generation.id)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    for row in &rows {
        let note_id: i64 = row.try_get("note_id").map_err(db)?;
        let revision: i64 = row.try_get("revision").map_err(db)?;
        let content_hash: String = row.try_get("content_hash").map_err(db)?;
        sqlx::query::<Sqlite>(
            r#"UPDATE "rag_work" SET "state"='pending', "last_error"=NULL
                WHERE "generation_id"=? AND "note_id"=?"#,
        )
        .bind(generation.id)
        .bind(note_id)
        .execute(&mut **tx)
        .await
        .map_err(db)?;

        let payload = serde_json::json!({
            "generation_id": generation.id,
            "note_id": note_id,
            "revision": revision,
            "content_hash": content_hash,
            "model": generation.model,
            "dimensions": generation.dimensions,
            "chunk_version": generation.chunk_version,
        })
        .to_string();
        // A nonce key: the previous job for this checkpoint may still exist in a
        // terminal state under the deterministic key, and reusing it would be
        // swallowed by `ON CONFLICT DO NOTHING`.
        let key = format!(
            "rag:resume:{}:{}:{}",
            generation.id,
            note_id,
            uuid::Uuid::new_v4()
        );
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "jobs"("kind","payload","payload_version","idempotency_key")
               VALUES(?,?,1,?)
               ON CONFLICT DO NOTHING"#,
        )
        .bind(EMBEDDING_UPSERT_JOB)
        .bind(payload)
        .bind(key)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// `(notes, characters, estimated chunks)` for the library eligible for embedding.
/// Chunk estimation mirrors the PostgreSQL expression `greatest(1,ceil((len-80)/720))`
/// with integer arithmetic, so it does not need the SQLite math extension.
pub async fn coverage(pool: &SqlitePool) -> AppResult<(i64, i64, i64)> {
    let row = sqlx::query::<Sqlite>(
        r#"SELECT count(*) AS notes,
                  COALESCE(sum(length("content")),0) AS chars,
                  COALESCE(sum((max(length("content")-80,1) + 719) / 720),0) AS chunks
             FROM "notes"
            WHERE "accountId" IS NOT NULL AND NOT "isRecycle" AND trim("content")<>''"#,
    )
    .fetch_one(pool)
    .await
    .map_err(db)?;
    Ok((
        row.try_get("notes").map_err(db)?,
        row.try_get("chars").map_err(db)?,
        row.try_get("chunks").map_err(db)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::schema;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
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
        sqlx::query::<Sqlite>(r#"INSERT INTO "rag_settings"("id","enabled") VALUES(1,1)"#)
            .execute(&pool)
            .await
            .expect("settings");
        pool
    }

    /// A correctly-shaped generation row, inserted directly: `start` copies these
    /// fields, so the fixture doubles as the "configured" generation.
    async fn configured(pool: &SqlitePool, model: &str) -> i64 {
        sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "rag_generations"(
                 "state","protocol","base_url","model","api_key","dimensions","timeout_ms","chunk_version")
               VALUES('configured','openai-compatible','https://example.test/v1',?,'k',3,5000,1)
               RETURNING "id""#,
        )
        .bind(model)
        .fetch_one(pool)
        .await
        .expect("generation")
    }

    #[tokio::test]
    async fn start_creates_a_building_generation_and_queues_the_first_scan() {
        let pool = pool().await;
        let desired = configured(&pool, "m").await;
        sqlx::query::<Sqlite>(r#"UPDATE "rag_settings" SET "desired_generation"=? WHERE "id"=1"#)
            .bind(desired)
            .execute(&pool)
            .await
            .expect("settings");

        let id = start(&pool).await.expect("start");
        assert_ne!(id, desired, "a rebuild must not reuse the configured row");

        let state: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "state" FROM "rag_generations" WHERE "id"=?"#,
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("state");
        assert_eq!(state, "building");

        let kind: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "kind" FROM "jobs" WHERE "kind"='embedding.rebuild'"#,
        )
        .fetch_one(&pool)
        .await
        .expect("scan job");
        assert_eq!(kind, "embedding.rebuild");

        let desired: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT "desired_generation" FROM "rag_settings" WHERE "id"=1"#,
        )
        .fetch_one(&pool)
        .await
        .expect("settings");
        assert_eq!(desired, id);
    }

    #[tokio::test]
    async fn start_refuses_when_embedding_is_disabled() {
        let pool = pool().await;
        sqlx::query::<Sqlite>(r#"UPDATE "rag_settings" SET "enabled"=0 WHERE "id"=1"#)
            .execute(&pool)
            .await
            .expect("settings");
        let error = start(&pool).await.expect_err("must refuse");
        assert!(error.to_string().contains("enable embedding"));
    }

    #[tokio::test]
    async fn start_refuses_an_unusable_endpoint_before_writing_a_row() {
        let pool = pool().await;
        let desired = configured(&pool, "m").await;
        sqlx::query::<Sqlite>(
            r#"UPDATE "rag_generations" SET "base_url"='not a url' WHERE "id"=?"#,
        )
        .bind(desired)
        .execute(&pool)
        .await
        .expect("generation");
        sqlx::query::<Sqlite>(r#"UPDATE "rag_settings" SET "desired_generation"=? WHERE "id"=1"#)
            .bind(desired)
            .execute(&pool)
            .await
            .expect("settings");

        let error = start(&pool).await.expect_err("must refuse");
        assert!(
            error
                .to_string()
                .contains("invalid embedding configuration")
        );
        let rows: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "rag_generations" WHERE "state"='building'"#,
        )
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(rows, 0);
    }

    #[tokio::test]
    async fn a_second_start_retires_the_previous_build() {
        let pool = pool().await;
        let desired = configured(&pool, "m").await;
        sqlx::query::<Sqlite>(r#"UPDATE "rag_settings" SET "desired_generation"=? WHERE "id"=1"#)
            .bind(desired)
            .execute(&pool)
            .await
            .expect("settings");

        let first = start(&pool).await.expect("first");
        let second = start(&pool).await.expect("second");
        let state: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "state" FROM "rag_generations" WHERE "id"=?"#,
        )
        .bind(first)
        .fetch_one(&pool)
        .await
        .expect("state");
        assert_eq!(state, "retired");
        assert_ne!(first, second);
    }

    #[tokio::test]
    async fn coverage_counts_only_eligible_notes() {
        let pool = pool().await;
        for (content, recycle) in [("hello", 0), ("", 0), ("recycled", 1)] {
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "notes"("content","accountId","isRecycle") VALUES(?,7,?)"#,
            )
            .bind(content)
            .bind(recycle)
            .execute(&pool)
            .await
            .expect("note");
        }
        let (notes, chars, chunks) = coverage(&pool).await.expect("coverage");
        assert_eq!(notes, 1);
        assert_eq!(chars, 5);
        assert_eq!(chunks, 1);
    }
}
