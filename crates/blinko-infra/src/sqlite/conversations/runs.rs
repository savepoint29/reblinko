use super::repository::{SqliteConversationRepository, conflict, db, decode, missing};
use blinko_core::{
    AppError, AppResult, domain::conversations::*, ports::conversations::ConversationRepository,
};
use sqlx::{Sqlite, SqlitePool, Transaction};
use uuid::Uuid;
// Reserve the SQLite writer before reading admission or lease state. The pool
// busy timeout bounds contention without read-to-write upgrade races.
pub(crate) async fn begin_bounded(pool: &SqlitePool) -> AppResult<Transaction<'_, Sqlite>> {
    pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)
}
pub(crate) async fn lock_identity(tx: &mut Transaction<'_, Sqlite>, id: Uuid) -> AppResult<()> {
    let locked: Option<String> = sqlx::query_scalar("SELECT id FROM ai_runs WHERE id=?1")
        .bind(id.to_string())
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    locked.ok_or_else(conflict)?;
    Ok(())
}
pub(crate) async fn live_on(
    tx: &mut Transaction<'_, Sqlite>,
    id: Uuid,
    token: Option<Uuid>,
) -> AppResult<bool> {
    // Evaluate the DB clock only after the row lock has actually been acquired.
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_runs WHERE id=?1 AND (?2 IS NULL OR lease_token=?2) AND status='running' AND NOT cancel_requested AND expires_at>CAST(unixepoch('subsec')*1000 AS INTEGER) AND created_at>CAST(unixepoch('subsec')*1000 AS INTEGER)-300000)")
        .bind(id.to_string()).bind(token.map(|t| t.to_string())).fetch_one(&mut **tx).await.map_err(db)
}
pub(crate) async fn lock(tx: &mut Transaction<'_, Sqlite>, lease: &RunLease) -> AppResult<()> {
    lock_identity(tx, lease.run_id).await?;
    if !live_on(tx, lease.run_id, Some(lease.token)).await? {
        return Err(conflict());
    }
    Ok(())
}
impl SqliteConversationRepository {
    pub(super) async fn claim_run(&self, owner: i64, id: Uuid) -> AppResult<RunLease> {
        self.get_run(owner, id).await?;
        let token = Uuid::new_v4();
        let mut tx = begin_bounded(&self.pool).await?;
        lock_identity(&mut tx, id).await?;
        if !live_on(&mut tx, id, None).await? {
            return Err(conflict());
        }
        let changed=sqlx::query("UPDATE ai_runs SET claimed=true,lease_token=?3,expires_at=min(CAST(unixepoch('subsec')*1000 AS INTEGER)+30000,created_at+300000) WHERE id=?1 AND account_id=?2 AND NOT claimed").bind(id.to_string()).bind(owner).bind(token.to_string()).execute(&mut *tx).await.map_err(db)?.rows_affected();
        if changed != 1 {
            return Err(conflict());
        }
        tx.commit().await.map_err(db)?;
        Ok(RunLease { run_id: id, token })
    }
    pub(super) async fn heartbeat_run(&self, l: &RunLease) -> AppResult<bool> {
        let mut tx = begin_bounded(&self.pool).await?;
        if let Err(error) = lock_identity(&mut tx, l.run_id).await {
            return match error {
                AppError::Conflict(_) => Ok(false),
                error => Err(error),
            };
        }
        if !live_on(&mut tx, l.run_id, Some(l.token)).await? {
            return Ok(false);
        }
        let changed = sqlx::query("UPDATE ai_runs SET expires_at=min(CAST(unixepoch('subsec')*1000 AS INTEGER)+30000,created_at+300000) WHERE id=?1")
            .bind(l.run_id.to_string()).execute(&mut *tx).await.map_err(db)?.rows_affected()==1;
        tx.commit().await.map_err(db)?;
        Ok(changed)
    }
    pub(super) async fn checkpoint_run(
        &self,
        l: &RunLease,
        text: &str,
        reasoning: &str,
    ) -> AppResult<()> {
        if text.len() > 4096 || reasoning.len() > 4096 {
            return Err(AppError::InvalidInput(
                "AI chunk exceeds checkpoint limit".into(),
            ));
        }
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, l).await?;
        let n=sqlx::query("UPDATE ai_messages SET content=content||?2,reasoning=reasoning||?3 WHERE run_id=?1 AND role='assistant' AND length(CAST(content AS BLOB))+length(CAST(?2 AS BLOB))<=1048576 AND length(CAST(reasoning AS BLOB))+length(CAST(?3 AS BLOB))<=1048576").bind(l.run_id.to_string()).bind(text).bind(reasoning).execute(&mut *tx).await.map_err(db)?.rows_affected();
        if n != 1 {
            return Err(AppError::InvalidInput(
                "AI output exceeded response limit".into(),
            ));
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub(super) async fn sources_run(
        &self,
        l: &RunLease,
        s: Vec<ConversationSource>,
    ) -> AppResult<()> {
        if s.len() > 8
            || s.iter()
                .any(|s| s.content.len() > 16384 || !s.distance.is_finite())
        {
            return Err(AppError::InvalidInput("invalid AI sources".into()));
        }
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, l).await?;
        sqlx::query("UPDATE ai_messages SET sources=?2 WHERE run_id=?1 AND role='assistant'")
            .bind(l.run_id.to_string())
            .bind(sqlx::types::Json(serde_json::to_value(s).map_err(db)?))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub(super) async fn finish_run(&self, l: &RunLease, o: RunOutcome) -> AppResult<()> {
        if o.status.is_running() {
            return Err(conflict());
        }
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, l).await?;
        let status = serde_json::to_value(o.status)
            .map_err(db)?
            .as_str()
            .ok_or_else(conflict)?
            .to_owned();
        sqlx::query("UPDATE ai_runs SET status=?2,error=?3 WHERE id=?1")
            .bind(l.run_id.to_string())
            .bind(&status)
            .bind(o.error)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("UPDATE ai_messages SET status=?2,usage=?3,finish_reason=?4 WHERE run_id=?1 AND role='assistant'").bind(l.run_id.to_string()).bind(status).bind(o.usage.map(sqlx::types::Json)).bind(o.finish_reason).execute(&mut *tx).await.map_err(db)?;
        reconcile_agent_run_on(&mut tx, l.run_id).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub(super) async fn cancel_run(&self, owner: i64, id: Uuid) -> AppResult<StoredRun> {
        self.get_run(owner, id).await?;
        let mut tx = begin_bounded(&self.pool).await?;
        let message:Option<String>=sqlx::query_scalar("UPDATE ai_runs SET status='cancelled',cancel_requested=true WHERE id=?1 AND account_id=?2 AND status='running' RETURNING assistant_message_id").bind(id.to_string()).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        if let Some(m) = message {
            sqlx::query("UPDATE ai_messages SET status='cancelled' WHERE id=?1")
                .bind(m)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        reconcile_agent_run_on(&mut tx, id).await?;
        let v: Option<sqlx::types::Json<serde_json::Value>> =
            sqlx::query_scalar("SELECT json_object('id',r.id,'conversation_id',r.conversation_id,'account_id',r.account_id,'input',json(r.input),'user_message_id',r.user_message_id,'assistant_message_id',r.assistant_message_id,'selection',json(r.selection),'model',r.model,'protocol',r.protocol,'status',r.status,'claimed',json(CASE WHEN r.claimed THEN 'true' ELSE 'false' END),'cancel_requested',json(CASE WHEN r.cancel_requested THEN 'true' ELSE 'false' END),'created_at',strftime('%Y-%m-%dT%H:%M:%fZ',r.created_at/1000.0,'unixepoch'),'error',r.error) FROM ai_runs r WHERE id=?1 AND account_id=?2")
                .bind(id.to_string())
                .bind(owner)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        tx.commit().await.map_err(db)?;
        decode(v.ok_or_else(missing)?)
    }
}

pub(crate) async fn reconcile_agent_on(
    tx: &mut Transaction<'_, Sqlite>,
    owner: i64,
) -> AppResult<()> {
    reconcile_agent(tx, Some(owner), None).await
}
pub(crate) async fn reconcile_agent_run_on(
    tx: &mut Transaction<'_, Sqlite>,
    run: Uuid,
) -> AppResult<()> {
    reconcile_agent(tx, None, Some(run)).await
}
async fn reconcile_agent(
    tx: &mut Transaction<'_, Sqlite>,
    owner: Option<i64>,
    run: Option<Uuid>,
) -> AppResult<()> {
    sqlx::query("UPDATE ai_agent_steps SET state=CASE WHEN state='executing' AND effect='confirm_remote' THEN 'outcome_unknown' ELSE 'cancelled' END,version=version+1,result=CASE WHEN state='executing' AND effect='confirm_remote' THEN json_object('content','Remote outcome is unknown; do not retry automatically','is_error',json('true'),'certainty','unknown','source_note_ids',json('[]')) ELSE result END,error=CASE WHEN state='executing' AND effect='confirm_remote' THEN 'Remote outcome is unknown; do not retry automatically' ELSE 'Agent run ended before tool completion' END WHERE run_id IN (SELECT id FROM ai_runs WHERE status<>'running' AND (?1 IS NULL OR account_id=?1) AND (?2 IS NULL OR id=?2)) AND state IN ('proposed','awaiting_approval','awaiting_answer','approved','executing')").bind(owner).bind(run.map(|r|r.to_string())).execute(&mut **tx).await.map_err(db)?;
    sqlx::query("UPDATE ai_agent_runs SET phase='finished' WHERE run_id IN (SELECT id FROM ai_runs WHERE status<>'running' AND (?1 IS NULL OR account_id=?1) AND (?2 IS NULL OR id=?2))").bind(owner).bind(run.map(|r|r.to_string())).execute(&mut **tx).await.map_err(db)?;
    Ok(())
}
