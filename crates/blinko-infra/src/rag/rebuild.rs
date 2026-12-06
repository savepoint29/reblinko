use super::config::{Config, db, insert};
use crate::jobs::{EnqueueOptions, enqueue_job_with_options};
use blinko_contract::jobs::{EMBEDDING_REBUILD_JOB, EmbeddingRebuildPayload, JobSpec};
use blinko_core::{AppError, AppResult};
use sqlx::{PgConnection, PgPool};
pub(super) async fn enqueue_scan(
    connection: &mut PgConnection,
    generation: i64,
    cursor: i32,
    retry: bool,
) -> AppResult<()> {
    let payload = serde_json::to_value(EmbeddingRebuildPayload {
        generation_id: generation,
        cursor,
    })
    .map_err(db)?;
    let key = if retry {
        format!("rag:scan:{generation}:{cursor}:{}", uuid::Uuid::new_v4())
    } else {
        format!("rag:scan:{generation}:{cursor}")
    };
    enqueue_job_with_options(
        connection,
        &JobSpec::new(EMBEDDING_REBUILD_JOB, payload),
        &EnqueueOptions::idempotent(key),
    )
    .await?;
    Ok(())
}
pub async fn start(pool: &PgPool) -> AppResult<i64> {
    let mut tx = pool.begin().await.map_err(db)?;
    let (enabled, desired): (bool, Option<i64>) =
        sqlx::query_as("SELECT enabled,desired_generation FROM rag_settings WHERE id=1 FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    if !enabled {
        return Err(AppError::InvalidInput(
            "enable embedding before rebuilding".into(),
        ));
    }
    let g: super::config::Generation = sqlx::query_as("SELECT * FROM rag_generations WHERE id=$1")
        .bind(desired.ok_or_else(|| AppError::InvalidInput("configure embeddings first".into()))?)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    let c = Config {
        enabled,
        protocol: g.protocol,
        base_url: g.base_url,
        model: g.model,
        api_key: g.api_key,
        dimensions: g.dimensions,
        timeout_ms: g.timeout_ms,
    };
    c.validate()?;
    sqlx::query("UPDATE rag_generations SET state='retired' WHERE state IN ('building','failed')")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let id = insert(&mut tx, &c, "building").await?;
    sqlx::query("UPDATE rag_generations SET scan_max_id=(SELECT COALESCE(max(id),0) FROM notes) WHERE id=$1").bind(id).execute(&mut *tx).await.map_err(db)?;
    sqlx::query("UPDATE rag_settings SET desired_generation=$1 WHERE id=1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    enqueue_scan(&mut tx, id, 0, false).await?;
    tx.commit().await.map_err(db)?;
    Ok(id)
}
pub async fn cancel(pool: &PgPool) -> AppResult<()> {
    let mut tx = pool.begin().await.map_err(db)?;
    sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query("UPDATE rag_generations SET state='retired' WHERE state IN ('building','failed')")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)
}
pub async fn resume(pool: &PgPool) -> AppResult<i64> {
    let mut tx = pool.begin().await.map_err(db)?;
    let (enabled, id): (bool, Option<i64>) =
        sqlx::query_as("SELECT enabled,desired_generation FROM rag_settings WHERE id=1 FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    if !enabled {
        return Err(AppError::InvalidInput(
            "enable embedding before resuming".into(),
        ));
    }
    let g: super::config::Generation = sqlx::query_as("SELECT * FROM rag_generations WHERE id=$1")
        .bind(id.ok_or_else(|| AppError::InvalidInput("no rebuild to resume".into()))?)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if !matches!(g.state.as_str(), "building" | "failed") {
        return Err(AppError::InvalidInput(
            "no unfinished rebuild to resume".into(),
        ));
    }
    sqlx::query("UPDATE rag_generations SET state='building' WHERE id=$1")
        .bind(g.id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    // A worker can die on its final attempt before the handler records failure.
    // Reclaim unfinished checkpoints that have no live queued/leased job, while
    // leaving live work and completed vectors intact.
    sqlx::query("UPDATE rag_work w SET state='failed',last_error='embedding job needs recovery' WHERE generation_id=$1 AND state='pending' AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.kind='embedding.upsert' AND j.payload->>'generation_id'=w.generation_id::text AND j.payload->>'note_id'=w.note_id::text AND j.payload->>'revision'=w.revision::text AND (j.state='pending' OR (j.state='running' AND j.lease_expires_at>now())))")
        .bind(g.id).execute(&mut *tx).await.map_err(db)?;
    // Retry only failed checkpoints; completed notes retain their existing vectors.
    let rows:Vec<(i32,i64,String)>=sqlx::query_as("UPDATE rag_work SET state='pending',last_error=NULL WHERE generation_id=$1 AND state='failed' RETURNING note_id,revision,content_hash").bind(g.id).fetch_all(&mut *tx).await.map_err(db)?;
    for (note, revision, hash) in rows {
        let payload = serde_json::json!({"generation_id":g.id,"note_id":note,"revision":revision,"content_hash":hash,"model":g.model,"dimensions":g.dimensions,"chunk_version":g.chunk_version});
        enqueue_job_with_options(
            &mut tx,
            &JobSpec::new("embedding.upsert", payload),
            &EnqueueOptions::idempotent(format!(
                "rag:resume:{}:{}:{}",
                g.id,
                note,
                uuid::Uuid::new_v4()
            )),
        )
        .await?;
    }
    if !g.scan_complete {
        enqueue_scan(&mut tx, g.id, g.scan_cursor, true).await?;
    }
    finalize(&mut tx, g.id).await?;
    tx.commit().await.map_err(db)?;
    Ok(g.id)
}
/// Caller holds rag_settings lock. Publication is atomic and checks current note coverage.
pub(super) async fn finalize(connection: &mut PgConnection, id: i64) -> AppResult<()> {
    let ready:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rag_generations WHERE id=$1 AND state='building' AND scan_complete)").bind(id).fetch_one(&mut *connection).await.map_err(db)?;
    if !ready {
        return Ok(());
    }
    let (pending,failed):(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE state='pending'),count(*) FILTER(WHERE state='failed') FROM rag_work WHERE generation_id=$1").bind(id).fetch_one(&mut *connection).await.map_err(db)?;
    if pending > 0 {
        return Ok(());
    }
    if failed > 0 {
        sqlx::query("UPDATE rag_generations SET state='failed' WHERE id=$1 AND state='building'")
            .bind(id)
            .execute(connection)
            .await
            .map_err(db)?;
        return Ok(());
    }
    let missing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes n WHERE n.\"accountId\" IS NOT NULL AND NOT n.\"isRecycle\" AND length(btrim(n.content))>0 AND NOT EXISTS(SELECT 1 FROM rag_work w WHERE w.generation_id=$1 AND w.note_id=n.id AND w.revision=n.revision AND w.content_hash=md5(n.content) AND w.state='done'))").bind(id).fetch_one(&mut *connection).await.map_err(db)?;
    if missing {
        return Ok(());
    }
    sqlx::query("UPDATE rag_generations SET state='retired' WHERE state='active' AND id<>$1")
        .bind(id)
        .execute(&mut *connection)
        .await
        .map_err(db)?;
    sqlx::query("UPDATE rag_generations SET state='active' WHERE id=$1 AND state='building'")
        .bind(id)
        .execute(&mut *connection)
        .await
        .map_err(db)?;
    sqlx::query("UPDATE rag_settings SET active_generation=$1 WHERE id=1")
        .bind(id)
        .execute(connection)
        .await
        .map_err(db)?;
    Ok(())
}
pub async fn coverage(pool: &PgPool) -> AppResult<(i64, i64, i64)> {
    sqlx::query_as("SELECT count(*),COALESCE(sum(length(content)),0)::bigint,COALESCE(sum(greatest(1,ceil(greatest(length(content)-80,1)::numeric/720))),0)::bigint FROM notes WHERE \"accountId\" IS NOT NULL AND NOT \"isRecycle\" AND length(btrim(content))>0").fetch_one(pool).await.map_err(db)
}
