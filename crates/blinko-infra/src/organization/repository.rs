use super::*;
use blinko_core::{
    AppError,
    domain::{
        note::{NotePatch, NoteRelations},
        organization::{OrganizationResult, append_tags, parse_result},
    },
};
use sqlx::{PgConnection, PgPool};
#[derive(Clone)]
pub struct Repository {
    pub pool: PgPool,
}
#[derive(sqlx::FromRow)]
pub(crate) struct Target {
    pub content: String,
    pub revision: i64,
    pub hash: String,
}
#[derive(sqlx::FromRow)]
struct ApplicationRecord {
    state: String,
    version: i64,
    input_revision: i64,
    input_hash: String,
    result: Option<serde_json::Value>,
    receipt: Option<serde_json::Value>,
    options: serde_json::Value,
}
impl Repository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn settings(&self, owner: i32) -> AppResult<Settings> {
        Ok(sqlx::query_as("SELECT version,automatic,tags,summary,model_id FROM ai_organization_settings WHERE owner_id=$1").bind(owner).fetch_optional(&self.pool).await.map_err(db)?.unwrap_or_default())
    }
    pub async fn save_settings(&self, owner: i32, s: Settings) -> AppResult<Settings> {
        if !s.tags && !s.summary || s.version < 1 {
            return Err(AppError::InvalidInput("select tags or summary".into()));
        }
        if s.model_id.is_some() || s.automatic {
            let c = crate::ai::catalog::load(&self.pool).await?;
            crate::ai::catalog::resolve(
                &c,
                blinko_core::domain::ai_catalog::AiFeature::Writing,
                s.model_id,
            )?;
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        crate::tags::serialize_save(&mut tx, owner).await?;
        sqlx::query(
            "INSERT INTO ai_organization_settings(owner_id) VALUES($1) ON CONFLICT DO NOTHING",
        )
        .bind(owner)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        let updated:Option<Settings>=sqlx::query_as("UPDATE ai_organization_settings SET version=version+1,automatic=$3,tags=$4,summary=$5,model_id=$6 WHERE owner_id=$1 AND version=$2 RETURNING version,automatic,tags,summary,model_id").bind(owner).bind(s.version).bind(s.automatic).bind(s.tags).bind(s.summary).bind(s.model_id).fetch_optional(&mut *tx).await.map_err(db)?;
        let updated = updated.ok_or_else(conflict)?;
        sqlx::query("UPDATE ai_organization SET state='stale',version=version+1,error='Organization settings changed.' WHERE owner_id=$1 AND origin='automatic' AND state IN ('queued','generating','ready')").bind(owner).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(updated)
    }
    pub async fn generate(
        &self,
        owner: i32,
        note: i32,
        model: Option<Uuid>,
    ) -> AppResult<OrganizationView> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        crate::tags::serialize_save(&mut tx, owner).await?;
        super::worker::reconcile(&mut tx, owner).await?;
        let _ = target(&mut tx, owner, note).await?;
        sqlx::query(
            "INSERT INTO ai_organization_settings(owner_id) VALUES($1) ON CONFLICT DO NOTHING",
        )
        .bind(owner)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("SELECT organization_enqueue(n,s,'manual',COALESCE($3,s.model_id)) FROM notes n JOIN ai_organization_settings s ON s.owner_id=n.\"accountId\" WHERE n.id=$1 AND s.owner_id=$2").bind(note).bind(owner).bind(model).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        self.get(owner, note).await
    }
    pub async fn get(&self, owner: i32, note: i32) -> AppResult<OrganizationView> {
        super::worker::reconcile(&mut *self.pool.acquire().await.map_err(db)?, owner).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes WHERE id=$1 AND \"accountId\"=$2 AND NOT \"isRecycle\")").bind(note).bind(owner).fetch_one(&self.pool).await.map_err(db)?;
        if !exists {
            return Err(AppError::NotFound("note not found".into()));
        }
        let mut suggestion:Option<Suggestion>=sqlx::query_as("SELECT id,version,state,origin,result,model,error,(extract(epoch from created_at)*1000)::bigint created_at_millis,NULL::text tag_append_preview FROM ai_organization WHERE note_id=$1 AND owner_id=$2 ORDER BY created_at DESC,id DESC LIMIT 1").bind(note).bind(owner).fetch_optional(&self.pool).await.map_err(db)?;
        if let Some(s) = &mut suggestion
            && s.state == "ready"
            && let Some(value) = &s.result
        {
            let r: OrganizationResult =
                serde_json::from_value(value.clone()).map_err(|_| conflict())?;
            let content: String =
                sqlx::query_scalar("SELECT content FROM notes WHERE id=$1 AND \"accountId\"=$2")
                    .bind(note)
                    .bind(owner)
                    .fetch_one(&self.pool)
                    .await
                    .map_err(db)?;
            s.tag_append_preview = append_tags(&content, &r.tags)
                .ok()
                .map(|appended| appended[content.len()..].to_owned());
        }
        let summary=sqlx::query_as("SELECT s.content,s.input_hash<>md5(n.content) stale FROM ai_organization_summaries s JOIN notes n ON n.id=s.note_id AND n.\"accountId\"=s.owner_id WHERE s.note_id=$1 AND s.owner_id=$2").bind(note).bind(owner).fetch_optional(&self.pool).await.map_err(db)?;
        Ok(OrganizationView {
            suggestion,
            summary,
        })
    }
    pub async fn reject(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        version: i64,
    ) -> AppResult<OrganizationView> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        crate::tags::serialize_save(&mut tx, owner).await?;
        target(&mut tx, owner, note).await?;
        let changed=sqlx::query("UPDATE ai_organization SET state='rejected',version=version+1 WHERE id=$1 AND owner_id=$2 AND note_id=$3 AND version=$4 AND state IN ('queued','ready','empty','failed','unknown','skipped')").bind(suggestion).bind(owner).bind(note).bind(version).execute(&mut *tx).await.map_err(db)?;
        if changed.rows_affected() != 1 {
            return Err(conflict());
        }
        tx.commit().await.map_err(db)?;
        self.get(owner, note).await
    }
    pub async fn apply(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        cmd: ApplyRequest,
    ) -> AppResult<OrganizationView> {
        if cmd.tags.len() > 5 || (!cmd.summary && cmd.tags.is_empty()) {
            return Err(AppError::InvalidInput(
                "select a suggested tag or summary".into(),
            ));
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SET LOCAL lock_timeout='500ms'")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        // Same configuration fence as catalog updates, before note/save locks.
        sqlx::query("SELECT pg_advisory_xact_lock(6064001)")
            .execute(&mut *tx)
            .await
            .map_err(db)?;

        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        crate::tags::serialize_save(&mut tx, owner).await?;
        let n = target(&mut tx, owner, note).await?;
        let row:Option<ApplicationRecord>=sqlx::query_as("SELECT state,version,input_revision,input_hash,result,receipt,options FROM ai_organization WHERE id=$1 AND note_id=$2 AND owner_id=$3 FOR UPDATE").bind(suggestion).bind(note).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        let ApplicationRecord {
            state,
            version,
            input_revision: revision,
            input_hash: hash,
            result,
            receipt,
            options,
        } = row.ok_or_else(|| AppError::NotFound("suggestion not found".into()))?;
        let receipt_cmd = serde_json::to_value(&cmd).map_err(|_| conflict())?;
        if state == "applied" {
            if receipt == Some(receipt_cmd) {
                tx.commit().await.map_err(db)?;
                return self.get(owner, note).await;
            }
            return Err(conflict());
        }
        if state != "ready" || version != cmd.version || n.revision != revision || n.hash != hash {
            return Err(conflict());
        }

        let model: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT model FROM ai_organization WHERE id=$1")
                .bind(suggestion)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if let Some(model) = model {
            let saved: blinko_core::domain::ai_catalog::ModelSelection =
                serde_json::from_value(model).map_err(|_| conflict())?;
            let c = crate::ai::catalog::load_on(&mut tx)
                .await
                .map_err(|_| conflict())?;
            let current = crate::ai::catalog::resolve(
                &c,
                blinko_core::domain::ai_catalog::AiFeature::Writing,
                saved.model_id,
            )
            .map_err(|_| conflict())?;
            if current.selection != saved {
                return Err(conflict());
            }
        }
        let options = serde_json::from_value(options).map_err(|_| conflict())?;
        let result = parse_result(&result.ok_or_else(conflict)?.to_string(), options)?;
        if cmd.tags.iter().any(|t| !result.tags.contains(t))
            || (cmd.summary && result.summary.is_empty())
        {
            return Err(AppError::InvalidInput(
                "selection does not match suggestion".into(),
            ));
        }
        let content = append_tags(&n.content, &cmd.tags)?;
        sqlx::query("SELECT set_config('blinko.organization_suppress','on',true)")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if content != n.content {
            crate::notes::update_in_transaction(
                &mut tx,
                owner,
                note,
                &NotePatch {
                    content: Some(content),
                    ..Default::default()
                },
                &NoteRelations::default(),
            )
            .await?
            .ok_or_else(conflict)?;
        }
        if cmd.summary {
            sqlx::query("INSERT INTO ai_organization_summaries(note_id,owner_id,content,input_hash,suggestion_id) SELECT id,$2,$3,md5(content),$4 FROM notes WHERE id=$1 ON CONFLICT(note_id) DO UPDATE SET owner_id=EXCLUDED.owner_id,content=EXCLUDED.content,input_hash=EXCLUDED.input_hash,suggestion_id=EXCLUDED.suggestion_id").bind(note).bind(owner).bind(&result.summary).bind(suggestion).execute(&mut *tx).await.map_err(db)?;
        }
        sqlx::query("UPDATE ai_organization SET state='applied',version=version+1,receipt=$2,error=NULL WHERE id=$1").bind(suggestion).bind(receipt_cmd).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        self.get(owner, note).await
    }
}
pub(crate) async fn target(c: &mut PgConnection, owner: i32, note: i32) -> AppResult<Target> {
    sqlx::query_as("SELECT content,revision,md5(content) hash FROM notes WHERE id=$1 AND \"accountId\"=$2 AND NOT \"isRecycle\" FOR UPDATE").bind(note).bind(owner).fetch_optional(c).await.map_err(db)?.ok_or_else(||AppError::NotFound("note not found".into()))
}
