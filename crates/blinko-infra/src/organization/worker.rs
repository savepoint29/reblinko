//! A dispatch checkpoint prevents automatic resends after an ambiguous outcome.
use super::*;
use crate::{
    ai::catalog,
    jobs::ClaimedJob,
    worker::{JobHandler, JobHandlerRegistry},
};
use async_trait::async_trait;
use blinko_core::{
    application::ai::AiService,
    domain::{
        ai::{AiError, AiFinishReason},
        ai_catalog::AiFeature,
        organization::{OrganizationOptions, parse_result},
    },
};
use sqlx::{PgConnection, PgPool};
use std::{sync::Arc, time::Duration};
#[derive(Clone)]
pub struct OrganizationJobHandler {
    pool: PgPool,
}
#[derive(sqlx::FromRow)]
struct Work {
    owner_id: i32,
    note_id: i32,
    state: String,
    input_revision: i64,
    input_hash: String,
    origin: String,
    settings_version: i64,
    options: serde_json::Value,
    requested_model: Option<Uuid>,
}
impl OrganizationJobHandler {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
pub fn register(registry: &mut JobHandlerRegistry, pool: PgPool) -> AppResult<()> {
    registry.register(
        "organization.generate",
        Arc::new(OrganizationJobHandler::new(pool)),
    )
}
pub(crate) async fn current_lease(c: &mut PgConnection, job: &ClaimedJob) -> AppResult<bool> {
    // Lock first, evaluate wall clock only after acquiring it.
    sqlx::query("SELECT id FROM jobs WHERE id=$1 FOR UPDATE")
        .bind(job.id)
        .execute(&mut *c)
        .await
        .map_err(db)?;
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=$1 AND state='running' AND lock_token=$2 AND lease_generation=$3 AND lease_expires_at>clock_timestamp())").bind(job.id).bind(job.lock_token).bind(job.lease_generation).fetch_one(c).await.map_err(db)
}
pub(crate) async fn reconcile(c: &mut PgConnection, owner: i32) -> AppResult<()> {
    sqlx::query("UPDATE ai_organization o SET state='stale',version=version+1,error='Model configuration changed. Generate again.' WHERE owner_id=$1 AND state='ready' AND model IS NOT NULL AND NOT EXISTS(SELECT 1 FROM config c WHERE c.key='p_ai.catalog.v1' AND c.\"userId\" IS NULL AND (c.config::jsonb->'definition'->>'enabled')::boolean AND c.config::jsonb->'definition'->>'revision'=o.model->>'configuration_revision')").bind(owner).execute(&mut *c).await.map_err(db)?;

    sqlx::query("UPDATE ai_organization o SET state=CASE WHEN o.state='generating' THEN 'unknown' ELSE 'failed' END,version=version+1,error=CASE WHEN o.state='generating' THEN 'Generation interrupted; retry may incur another charge.' ELSE 'Task exhausted before dispatch. Generate again.' END WHERE owner_id=$1 AND ((o.state='generating' AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.id=o.job_id AND j.state='running' AND j.lease_expires_at>clock_timestamp())) OR (o.state='queued' AND EXISTS(SELECT 1 FROM jobs j WHERE j.id=o.job_id AND j.state='dead')))").bind(owner).execute(c).await.map_err(db)?;
    Ok(())
}
#[async_trait]
impl JobHandler for OrganizationJobHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        let id = job
            .payload
            .get("id")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| AppError::InvalidInput("invalid organization job".into()))?;
        if job.kind != "organization.generate" || job.payload_version != 1 {
            return Err(AppError::InvalidInput(
                "invalid organization job version".into(),
            ));
        }
        let owner: Option<i32> =
            sqlx::query_scalar("SELECT owner_id FROM ai_organization WHERE id=$1 AND job_id=$2")
                .bind(id)
                .bind(job.id)
                .fetch_optional(&self.pool)
                .await
                .map_err(db)?;
        let Some(owner) = owner else { return Ok(()) };
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SET LOCAL lock_timeout='500ms'")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("SELECT pg_advisory_xact_lock(6064001)")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        crate::tags::serialize_save(&mut tx, owner).await?;
        let note: i32 = sqlx::query_scalar("SELECT note_id FROM ai_organization WHERE id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        let n = match super::repository::target(&mut tx, owner, note).await {
            Ok(n) => n,
            Err(AppError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        sqlx::query("SELECT owner_id FROM ai_organization_settings WHERE owner_id=$1 FOR UPDATE")
            .bind(owner)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let w:Work=sqlx::query_as("SELECT owner_id,note_id,state,input_revision,input_hash,origin,settings_version,options,requested_model FROM ai_organization WHERE id=$1 FOR UPDATE").bind(id).fetch_one(&mut *tx).await.map_err(db)?;
        if !current_lease(&mut tx, job).await? {
            return Ok(());
        }
        if w.state == "generating" {
            sqlx::query("UPDATE ai_organization SET state='unknown',version=version+1,error='Generation interrupted; retry may incur another charge.' WHERE id=$1").bind(id).execute(&mut *tx).await.map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Ok(());
        }
        if w.state != "queued" {
            return Ok(());
        }
        let active_settings:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_organization_settings WHERE owner_id=$1 AND version=$2 AND automatic)").bind(owner).bind(w.settings_version).fetch_one(&mut *tx).await.map_err(db)?;
        if w.input_revision != n.revision
            || w.input_hash != n.hash
            || (w.origin == "automatic" && !active_settings)
        {
            terminal(&mut tx, id, "stale", "Note or settings changed.").await?;
            tx.commit().await.map_err(db)?;
            return Ok(());
        }
        reconcile(&mut tx, owner).await?;
        let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_organization_dispatches d JOIN jobs j ON j.id=d.job_id WHERE d.owner_id=$1 AND d.id<>$2 AND j.state='running' AND j.lease_expires_at>clock_timestamp())").bind(owner).bind(id).fetch_one(&mut *tx).await.map_err(db)?;
        let calls:i64=sqlx::query_scalar("SELECT count(*) FROM ai_organization_dispatches WHERE owner_id=$1 AND dispatched_at>clock_timestamp()-interval '1 hour'").bind(owner).fetch_one(&mut *tx).await.map_err(db)?;
        if busy || calls >= 60 {
            terminal(
                &mut tx,
                id,
                "skipped",
                if busy {
                    "Another note is generating. Try again later."
                } else {
                    "Hourly AI organization limit reached."
                },
            )
            .await?;
            tx.commit().await.map_err(db)?;
            return Ok(());
        }
        let resolved = match catalog::load_on(&mut tx)
            .await
            .and_then(|c| catalog::resolve(&c, AiFeature::Writing, w.requested_model))
        {
            Ok(m) => m,
            Err(_) => {
                terminal(&mut tx, id, "failed", "Configured AI model is unavailable.").await?;
                tx.commit().await.map_err(db)?;
                return Ok(());
            }
        };
        let options: OrganizationOptions =
            serde_json::from_value(w.options.clone()).map_err(|_| conflict())?;
        let request = match super::request::build_request(&resolved, n.content, options) {
            Ok(request) => request,
            Err(_) => {
                terminal(
                    &mut tx,
                    id,
                    "failed",
                    "Note exceeds model context budget. Content was not sent or truncated.",
                )
                .await?;
                tx.commit().await.map_err(db)?;
                return Ok(());
            }
        };
        let mut provider_config = resolved.provider;
        provider_config.timeout_ms = provider_config.timeout_ms.min(60000);
        let provider = match provider_config.provider() {
            Ok(p) => p,
            Err(_) => {
                terminal(
                    &mut tx,
                    id,
                    "failed",
                    "AI provider configuration is invalid.",
                )
                .await?;
                tx.commit().await.map_err(db)?;
                return Ok(());
            }
        };
        let snapshot = serde_json::to_value(&resolved.selection).map_err(|_| conflict())?;
        sqlx::query("UPDATE ai_organization SET state='generating',version=version+1,model=$2,dispatched_at=clock_timestamp() WHERE id=$1").bind(id).bind(snapshot).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        let service = AiService::new(Arc::new(provider));
        let call = tokio::time::timeout(Duration::from_secs(60), service.complete(request));
        tokio::pin!(call);
        let mut poll = tokio::time::interval(Duration::from_millis(500));
        poll.tick().await;
        let response = loop {
            tokio::select! {r=&mut call=>break Some(r),_=poll.tick()=>{if !self.live(id,job,&w,resolved.selection.configuration_revision).await? {break None;}}}
        };
        let (state, result, error) = match response {
            Some(Ok(Ok(done))) if done.finish_reason == AiFinishReason::Stop => {
                match parse_result(&done.text, options) {
                    Ok(r) => {
                        let state = if r.tags.is_empty() && r.summary.is_empty() {
                            "empty"
                        } else {
                            "ready"
                        };
                        (
                            state,
                            Some(serde_json::to_value(r).map_err(|_| conflict())?),
                            None,
                        )
                    }
                    Err(_) => (
                        "failed",
                        None,
                        Some("Model returned invalid organization JSON."),
                    ),
                }
            }
            Some(Ok(Ok(_))) => (
                "failed",
                None,
                Some("Model output was truncated or incomplete."),
            ),
            Some(Ok(Err(
                AiError::Unauthorized
                | AiError::Forbidden
                | AiError::ProviderRejected
                | AiError::InvalidConfiguration
                | AiError::OutputLimitExceeded
                | AiError::RateLimited { .. },
            ))) => (
                "failed",
                None,
                Some(
                    "AI provider rejected the request or output limit. Check model configuration.",
                ),
            ),
            _ => (
                "unknown",
                None,
                Some("Generation outcome unknown; retry may incur another charge."),
            ),
        };
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SET LOCAL lock_timeout='500ms'")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("SELECT pg_advisory_xact_lock(6064001)")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        crate::tags::serialize_save(&mut tx, owner).await?;
        let n = match super::repository::target(&mut tx, owner, note).await {
            Ok(n) => n,
            Err(AppError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        sqlx::query("SELECT id FROM ai_organization WHERE id=$1 FOR UPDATE")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if !current_lease(&mut tx, job).await? {
            return Ok(());
        }
        let valid_catalog = catalog::load_on(&mut tx).await.is_ok_and(|c| {
            c.definition.enabled
                && Some(c.definition.revision) == resolved.selection.configuration_revision
        });
        let valid_settings:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_organization_settings WHERE owner_id=$1 AND automatic AND version=$2)").bind(owner).bind(w.settings_version).fetch_one(&mut *tx).await.map_err(db)?;
        let valid = n.revision == w.input_revision
            && n.hash == w.input_hash
            && valid_catalog
            && (w.origin != "automatic" || valid_settings);
        sqlx::query("UPDATE ai_organization SET state=$2,result=$3,error=$4,version=version+1 WHERE id=$1 AND state='generating'").bind(id).bind(if valid{state}else{"stale"}).bind(if valid{result}else{None}).bind(if valid{error}else{Some("Note, settings or model changed.")}).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }
}
impl OrganizationJobHandler {
    async fn live(
        &self,
        id: Uuid,
        job: &ClaimedJob,
        w: &Work,
        catalog_revision: Option<i64>,
    ) -> AppResult<bool> {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_organization o JOIN notes n ON n.id=o.note_id AND n.\"accountId\"=o.owner_id JOIN jobs j ON j.id=o.job_id JOIN ai_organization_settings s ON s.owner_id=o.owner_id WHERE o.id=$1 AND o.owner_id=$2 AND o.note_id=$3 AND o.state='generating' AND n.revision=o.input_revision AND md5(n.content)=o.input_hash AND NOT n.\"isRecycle\" AND (o.origin='manual' OR (s.automatic AND s.version=o.settings_version)) AND j.state='running' AND j.lock_token=$4 AND j.lease_generation=$5 AND j.lease_expires_at>clock_timestamp())").bind(id).bind(w.owner_id).bind(w.note_id).bind(job.lock_token).bind(job.lease_generation).fetch_one(&self.pool).await.map_err(db)?;
        if !valid {
            return Ok(false);
        }
        Ok(catalog::load(&self.pool)
            .await
            .is_ok_and(|c| c.definition.enabled && Some(c.definition.revision) == catalog_revision))
    }
}
async fn terminal(c: &mut PgConnection, id: Uuid, state: &str, error: &str) -> AppResult<()> {
    sqlx::query("UPDATE ai_organization SET state=$2,error=$3,version=version+1 WHERE id=$1")
        .bind(id)
        .bind(state)
        .bind(error)
        .execute(c)
        .await
        .map_err(db)?;
    Ok(())
}
