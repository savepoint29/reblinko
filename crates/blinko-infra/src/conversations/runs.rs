use super::repository::{PostgresConversationRepository, conflict, db, decode, missing};
use blinko_core::{
    AppError, AppResult, domain::conversations::*, ports::conversations::ConversationRepository,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;
// Server-side cancellation complements the request deadline: dropping a SQLx
// future alone must not leave a blocked statement holding the run row lock.
pub(crate) async fn begin_bounded(pool: &PgPool) -> AppResult<Transaction<'_, Postgres>> {
    let mut tx = pool.begin().await.map_err(db)?;
    sqlx::query("SET LOCAL statement_timeout = '500ms'")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query("SET LOCAL lock_timeout = '500ms'")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    Ok(tx)
}
pub(crate) async fn lock_identity(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> AppResult<()> {
    let locked: Option<Uuid> = sqlx::query_scalar("SELECT id FROM ai_runs WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    locked.ok_or_else(conflict)?;
    Ok(())
}
pub(crate) async fn live_on(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    token: Option<Uuid>,
) -> AppResult<bool> {
    // Evaluate the DB clock only after the row lock has actually been acquired.
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_runs WHERE id=$1 AND ($2::uuid IS NULL OR lease_token=$2) AND status='running' AND NOT cancel_requested AND expires_at>clock_timestamp() AND created_at>clock_timestamp()-interval '5 minutes')")
        .bind(id).bind(token).fetch_one(&mut **tx).await.map_err(db)
}
pub(crate) async fn lock(tx: &mut Transaction<'_, Postgres>, lease: &RunLease) -> AppResult<()> {
    lock_identity(tx, lease.run_id).await?;
    if !live_on(tx, lease.run_id, Some(lease.token)).await? {
        return Err(conflict());
    }
    Ok(())
}
impl PostgresConversationRepository {
    pub(super) async fn claim_run(&self, owner: i64, id: Uuid) -> AppResult<RunLease> {
        self.get_run(owner, id).await?;
        let token = Uuid::new_v4();
        let mut tx = begin_bounded(&self.pool).await?;
        lock_identity(&mut tx, id).await?;
        if !live_on(&mut tx, id, None).await? {
            return Err(conflict());
        }
        let changed=sqlx::query("UPDATE ai_runs SET claimed=true,lease_token=$3,expires_at=least(clock_timestamp()+interval '30 seconds',created_at+interval '5 minutes') WHERE id=$1 AND account_id=$2 AND NOT claimed").bind(id).bind(owner).bind(token).execute(&mut *tx).await.map_err(db)?.rows_affected();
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
        let changed = sqlx::query("UPDATE ai_runs SET expires_at=least(clock_timestamp()+interval '30 seconds',created_at+interval '5 minutes') WHERE id=$1")
            .bind(l.run_id).execute(&mut *tx).await.map_err(db)?.rows_affected()==1;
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
        let n=sqlx::query("UPDATE ai_messages SET content=content||$2,reasoning=reasoning||$3 WHERE run_id=$1 AND role='assistant' AND octet_length(content)+octet_length($2)<=1048576 AND octet_length(reasoning)+octet_length($3)<=1048576").bind(l.run_id).bind(text).bind(reasoning).execute(&mut *tx).await.map_err(db)?.rows_affected();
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
        sqlx::query("UPDATE ai_messages SET sources=$2 WHERE run_id=$1 AND role='assistant'")
            .bind(l.run_id)
            .bind(serde_json::to_value(s).map_err(db)?)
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
        sqlx::query("UPDATE ai_runs SET status=$2,error=$3 WHERE id=$1")
            .bind(l.run_id)
            .bind(&status)
            .bind(o.error)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("UPDATE ai_messages SET status=$2,usage=$3,finish_reason=$4 WHERE run_id=$1 AND role='assistant'").bind(l.run_id).bind(status).bind(o.usage).bind(o.finish_reason).execute(&mut *tx).await.map_err(db)?;
        reconcile_agent_run_on(&mut tx, l.run_id).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub(super) async fn cancel_run(&self, owner: i64, id: Uuid) -> AppResult<StoredRun> {
        self.get_run(owner, id).await?;
        let mut tx = begin_bounded(&self.pool).await?;
        let message:Option<Uuid>=sqlx::query_scalar("UPDATE ai_runs SET status='cancelled',cancel_requested=true WHERE id=$1 AND account_id=$2 AND status='running' RETURNING assistant_message_id").bind(id).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        if let Some(m) = message {
            sqlx::query("UPDATE ai_messages SET status='cancelled' WHERE id=$1")
                .bind(m)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        reconcile_agent_run_on(&mut tx, id).await?;
        let v: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT to_jsonb(r) FROM ai_runs r WHERE id=$1 AND account_id=$2")
                .bind(id)
                .bind(owner)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        tx.commit().await.map_err(db)?;
        decode(v.ok_or_else(missing)?)
    }
}

pub(crate) async fn reconcile_agent_on(
    tx: &mut Transaction<'_, Postgres>,
    owner: i64,
) -> AppResult<()> {
    reconcile_agent(tx, Some(owner), None).await
}
pub(crate) async fn reconcile_agent_run_on(
    tx: &mut Transaction<'_, Postgres>,
    run: Uuid,
) -> AppResult<()> {
    reconcile_agent(tx, None, Some(run)).await
}
async fn reconcile_agent(
    tx: &mut Transaction<'_, Postgres>,
    owner: Option<i64>,
    run: Option<Uuid>,
) -> AppResult<()> {
    sqlx::query("UPDATE ai_agent_steps s SET state=CASE WHEN s.state='executing' AND s.effect='confirm_remote' THEN 'outcome_unknown' ELSE 'cancelled' END,version=s.version+1,result=CASE WHEN s.state='executing' AND s.effect='confirm_remote' THEN jsonb_build_object('content','Remote outcome is unknown; do not retry automatically','is_error',true,'certainty','unknown','source_note_ids','[]'::jsonb) ELSE s.result END,error=CASE WHEN s.state='executing' AND s.effect='confirm_remote' THEN 'Remote outcome is unknown; do not retry automatically' ELSE 'Agent run ended before tool completion' END FROM ai_runs r WHERE r.id=s.run_id AND r.status<>'running' AND ($1::bigint IS NULL OR r.account_id=$1) AND ($2::uuid IS NULL OR r.id=$2) AND s.state IN ('proposed','awaiting_approval','awaiting_answer','approved','executing')").bind(owner).bind(run).execute(&mut **tx).await.map_err(db)?;
    sqlx::query("UPDATE ai_agent_runs a SET phase='finished' FROM ai_runs r WHERE a.run_id=r.id AND r.status<>'running' AND ($1::bigint IS NULL OR r.account_id=$1) AND ($2::uuid IS NULL OR r.id=$2)").bind(owner).bind(run).execute(&mut **tx).await.map_err(db)?;
    Ok(())
}
