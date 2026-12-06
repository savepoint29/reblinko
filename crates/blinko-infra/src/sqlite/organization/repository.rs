use super::*;
use blinko_core::domain::{
    ai_catalog::{AiFeature, ModelSelection},
    organization::{OrganizationOptions, OrganizationResult, append_tags, parse_result},
};
use sqlx::{Row, SqliteConnection, SqlitePool};
use uuid::Uuid;
#[derive(Clone)]
pub struct Repository {
    pub pool: SqlitePool,
}
#[derive(sqlx::FromRow)]
struct Target {
    content: String,
    revision: i64,
}
async fn target(c: &mut SqliteConnection, owner: i32, note: i32) -> AppResult<Target> {
    sqlx::query_as(
        "SELECT content,revision FROM notes WHERE id=? AND \"accountId\"=? AND NOT \"isRecycle\"",
    )
    .bind(note)
    .bind(owner)
    .fetch_optional(c)
    .await
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound("note not found".into()))
}
async fn settings_on(c: &mut SqliteConnection, owner: i32) -> AppResult<Settings> {
    let row=sqlx::query("SELECT version,automatic,tags,summary,model_id FROM ai_organization_settings WHERE owner_id=?").bind(owner).fetch_optional(c).await.map_err(db)?;
    let Some(r) = row else {
        return Ok(Settings::default());
    };
    Ok(Settings {
        version: r.try_get("version").map_err(db)?,
        automatic: r.try_get("automatic").map_err(db)?,
        tags: r.try_get("tags").map_err(db)?,
        summary: r.try_get("summary").map_err(db)?,
        model_id: r
            .try_get::<Option<String>, _>("model_id")
            .map_err(db)?
            .map(|s| Uuid::parse_str(&s).map_err(|_| conflict()))
            .transpose()?,
    })
}
impl Repository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
    pub async fn settings(&self, owner: i32) -> AppResult<Settings> {
        settings_on(&mut *self.pool.acquire().await.map_err(db)?, owner).await
    }
    pub async fn save_settings(&self, owner: i32, s: Settings) -> AppResult<Settings> {
        if (!s.tags && !s.summary) || s.version < 1 {
            return Err(AppError::InvalidInput("select tags or summary".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        if s.model_id.is_some() || s.automatic {
            let c = super::super::catalog::load_on(&mut tx).await?;
            crate::ai::catalog::resolve(&c, AiFeature::Writing, s.model_id)?;
        }
        sqlx::query(
            "INSERT INTO ai_organization_settings(owner_id) VALUES(?) ON CONFLICT DO NOTHING",
        )
        .bind(owner)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        let n=sqlx::query("UPDATE ai_organization_settings SET version=version+1,automatic=?,tags=?,summary=?,model_id=? WHERE owner_id=? AND version=?").bind(s.automatic).bind(s.tags).bind(s.summary).bind(s.model_id.map(|v|v.to_string())).bind(owner).bind(s.version).execute(&mut *tx).await.map_err(db)?.rows_affected();
        if n != 1 {
            return Err(conflict());
        }
        sqlx::query("UPDATE ai_organization SET state='stale',version=version+1,error='Organization settings changed.' WHERE owner_id=? AND origin='automatic' AND state IN ('queued','generating','ready')").bind(owner).execute(&mut *tx).await.map_err(db)?;
        let saved = settings_on(&mut tx, owner).await?;
        tx.commit().await.map_err(db)?;
        Ok(saved)
    }
    pub async fn generate(
        &self,
        owner: i32,
        note: i32,
        model: Option<Uuid>,
    ) -> AppResult<OrganizationView> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        Self::enqueue_on(&mut tx, owner, note, model, false).await?;
        tx.commit().await.map_err(db)?;
        self.get(owner, note).await
    }
    /// Called by the canonical note writer only for eligible creates/content edits.
    /// Restores, ownership changes, metadata writes and apply must not invoke this.
    /// Called from the canonical managed note transaction. Invalidating old work
    /// precedes eligibility checks, so recycle/blank/restore never leave it live.
    pub(crate) async fn note_changed_on(
        c: &mut SqliteConnection,
        owner: i64,
        note: i64,
        eligible: bool,
    ) -> AppResult<()> {
        sqlx::query("UPDATE ai_organization SET state='stale',version=version+1,error='Note changed. Generate new suggestions.' WHERE note_id=? AND state IN ('queued','generating','ready')")
            .bind(note).execute(&mut *c).await.map_err(db)?;
        if !eligible {
            return Ok(());
        }
        let enabled: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ai_organization_settings WHERE owner_id=? AND automatic)",
        )
        .bind(owner)
        .fetch_one(&mut *c)
        .await
        .map_err(db)?;
        if enabled {
            Self::enqueue_on(
                c,
                i32::try_from(owner).map_err(|_| conflict())?,
                i32::try_from(note).map_err(|_| conflict())?,
                None,
                true,
            )
            .await?;
        }
        Ok(())
    }
    pub async fn enqueue_automatic(&self, owner: i32, note: i32) -> AppResult<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        Self::enqueue_on(&mut tx, owner, note, None, true).await?;
        tx.commit().await.map_err(db)
    }
    pub async fn enqueue_on(
        c: &mut SqliteConnection,
        owner: i32,
        note: i32,
        model: Option<Uuid>,
        automatic: bool,
    ) -> AppResult<()> {
        let n = target(c, owner, note).await?;
        sqlx::query(
            "INSERT INTO ai_organization_settings(owner_id) VALUES(?) ON CONFLICT DO NOTHING",
        )
        .bind(owner)
        .execute(&mut *c)
        .await
        .map_err(db)?;
        let s = settings_on(c, owner).await?;
        if automatic && (!s.automatic || n.content.trim().is_empty()) {
            return Ok(());
        }
        // Invalidate edited input before checking the unique active-note fence.
        sqlx::query("UPDATE ai_organization SET state='stale',version=version+1,error='Note changed.' WHERE note_id=? AND state IN ('queued','generating','ready') AND (owner_id<>? OR input_revision<>? OR input_hash<>?)").bind(note).bind(owner).bind(n.revision).bind(hash(&n.content)).execute(&mut *c).await.map_err(db)?;
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_organization WHERE note_id=? AND owner_id=? AND state IN ('queued','generating'))").bind(note).bind(owner).fetch_one(&mut *c).await.map_err(db)?;
        if active {
            return Ok(());
        }
        sqlx::query("UPDATE ai_organization SET state='stale',version=version+1,error='New generation requested.' WHERE note_id=? AND owner_id=? AND state='ready'").bind(note).bind(owner).execute(&mut *c).await.map_err(db)?;
        let pending:i64=sqlx::query_scalar("SELECT count(*) FROM ai_organization WHERE owner_id=? AND state IN ('queued','generating')").bind(owner).fetch_one(&mut *c).await.map_err(db)?;
        let id = Uuid::new_v4().to_string();
        let now = now();
        sqlx::query("INSERT INTO ai_organization(id,owner_id,note_id,origin,settings_version,input_revision,input_hash,options,requested_model,state,error,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)").bind(&id).bind(owner).bind(note).bind(if automatic{"automatic"}else{"manual"}).bind(s.version).bind(n.revision).bind(hash(&n.content)).bind(serde_json::json!({"tags":s.tags,"summary":s.summary}).to_string()).bind(model.or(s.model_id).map(|v|v.to_string())).bind(if pending>=20{"skipped"}else{"queued"}).bind(if pending>=20{Some("Too many queued notes. Try again later.")}else{None}).bind(now).execute(&mut *c).await.map_err(db)?;
        if pending < 20 {
            let job:i64=sqlx::query_scalar("INSERT INTO jobs(kind,payload,payload_version,max_attempts,available_at,idempotency_key) VALUES('organization.generate',?,1,3,?,?) RETURNING id").bind(serde_json::json!({"id":id}).to_string()).bind(now+if automatic{10000}else{0}).bind(format!("organization:{id}")).fetch_one(&mut *c).await.map_err(db)?;
            sqlx::query("UPDATE ai_organization SET job_id=? WHERE id=?")
                .bind(job)
                .bind(id)
                .execute(&mut *c)
                .await
                .map_err(db)?;
        }
        Ok(())
    }
    pub async fn get(&self, owner: i32, note: i32) -> AppResult<OrganizationView> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let n = target(&mut tx, owner, note).await?;
        reconcile(&mut tx, owner, note, &n).await?;
        let r=sqlx::query("SELECT * FROM ai_organization WHERE owner_id=? AND note_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1").bind(owner).bind(note).fetch_optional(&mut *tx).await.map_err(db)?;
        let suggestion = r
            .map(|r| -> AppResult<Suggestion> {
                let result = json_field(&r, "result")?;
                let state: String = r.try_get("state").map_err(db)?;
                let preview = if state == "ready" {
                    result
                        .clone()
                        .and_then(|v| serde_json::from_value::<OrganizationResult>(v).ok())
                        .and_then(|v| append_tags(&n.content, &v.tags).ok())
                        .map(|v| v[n.content.len()..].to_owned())
                } else {
                    None
                };
                Ok(Suggestion {
                    id: Uuid::parse_str(&r.try_get::<String, _>("id").map_err(db)?)
                        .map_err(|_| conflict())?,
                    version: r.try_get("version").map_err(db)?,
                    state,
                    origin: r.try_get("origin").map_err(db)?,
                    result,
                    model: json_field(&r, "model")?,
                    error: r.try_get("error").map_err(db)?,
                    created_at_millis: r.try_get("created_at").map_err(db)?,
                    tag_append_preview: preview,
                })
            })
            .transpose()?;
        let summary=sqlx::query("SELECT content,input_hash FROM ai_organization_summaries WHERE owner_id=? AND note_id=?").bind(owner).bind(note).fetch_optional(&mut *tx).await.map_err(db)?.map(|r|->AppResult<Summary>{Ok(Summary{content:r.try_get("content").map_err(db)?,stale:r.try_get::<String,_>("input_hash").map_err(db)?!=hash(&n.content)})}).transpose()?;
        tx.commit().await.map_err(db)?;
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
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        target(&mut tx, owner, note).await?;
        let n=sqlx::query("UPDATE ai_organization SET state='rejected',version=version+1 WHERE id=? AND owner_id=? AND note_id=? AND version=? AND state IN ('queued','ready','empty','failed','unknown','skipped')").bind(suggestion.to_string()).bind(owner).bind(note).bind(version).execute(&mut *tx).await.map_err(db)?.rows_affected();
        if n != 1 {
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
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let n = target(&mut tx, owner, note).await?;
        let r =
            sqlx::query("SELECT * FROM ai_organization WHERE id=? AND owner_id=? AND note_id=?")
                .bind(suggestion.to_string())
                .bind(owner)
                .bind(note)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?
                .ok_or_else(|| AppError::NotFound("suggestion not found".into()))?;
        let receipt = serde_json::to_value(&cmd).map_err(|_| conflict())?;
        if r.try_get::<String, _>("state").map_err(db)? == "applied" {
            if json_field(&r, "receipt")? != Some(receipt) {
                return Err(conflict());
            }
            tx.commit().await.map_err(db)?;
            return self.get(owner, note).await;
        }
        if r.try_get::<String, _>("state").map_err(db)? != "ready"
            || r.try_get::<i64, _>("version").map_err(db)? != cmd.version
            || r.try_get::<i64, _>("input_revision").map_err(db)? != n.revision
            || r.try_get::<String, _>("input_hash").map_err(db)? != hash(&n.content)
        {
            return Err(conflict());
        }
        if !valid_settings(&mut tx, &r).await? || !valid_model(&mut tx, &r).await? {
            return Err(conflict());
        }
        let options: OrganizationOptions =
            serde_json::from_str(&r.try_get::<String, _>("options").map_err(db)?)
                .map_err(|_| conflict())?;
        let result = parse_result(&r.try_get::<String, _>("result").map_err(db)?, options)?;
        if cmd.tags.iter().any(|t| !result.tags.contains(t))
            || (cmd.summary && result.summary.is_empty())
        {
            return Err(AppError::InvalidInput(
                "selection does not match suggestion".into(),
            ));
        }
        let content = append_tags(&n.content, &cmd.tags)?;
        if content != n.content {
            super::super::notes::organization_update_on(&mut tx, owner, note, &content).await?;
        }
        if cmd.summary {
            sqlx::query("INSERT INTO ai_organization_summaries(note_id,owner_id,content,input_hash,suggestion_id) VALUES(?,?,?,?,?) ON CONFLICT(note_id) DO UPDATE SET owner_id=excluded.owner_id,content=excluded.content,input_hash=excluded.input_hash,suggestion_id=excluded.suggestion_id").bind(note).bind(owner).bind(result.summary).bind(hash(&content)).bind(suggestion.to_string()).execute(&mut *tx).await.map_err(db)?;
        }
        sqlx::query("UPDATE ai_organization SET state='applied',version=version+1,receipt=?,error=NULL WHERE id=?").bind(receipt.to_string()).bind(suggestion.to_string()).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        self.get(owner, note).await
    }
}
fn json_field(r: &sqlx::sqlite::SqliteRow, key: &str) -> AppResult<Option<serde_json::Value>> {
    r.try_get::<Option<String>, _>(key)
        .map_err(db)?
        .map(|v| serde_json::from_str(&v).map_err(|_| conflict()))
        .transpose()
}
async fn valid_settings(c: &mut SqliteConnection, r: &sqlx::sqlite::SqliteRow) -> AppResult<bool> {
    if r.try_get::<String, _>("origin").map_err(db)? != "automatic" {
        return Ok(true);
    }
    let s = settings_on(c, r.try_get("owner_id").map_err(db)?).await?;
    Ok(s.automatic && s.version == r.try_get::<i64, _>("settings_version").map_err(db)?)
}
async fn valid_model(c: &mut SqliteConnection, r: &sqlx::sqlite::SqliteRow) -> AppResult<bool> {
    let Some(v) = json_field(r, "model")? else {
        return Ok(true);
    };
    let saved: ModelSelection = serde_json::from_value(v).map_err(|_| conflict())?;
    Ok(super::super::catalog::load_on(c)
        .await
        .and_then(|c| crate::ai::catalog::resolve(&c, AiFeature::Writing, saved.model_id))
        .is_ok_and(|current| current.selection == saved))
}
async fn reconcile(c: &mut SqliteConnection, owner: i32, note: i32, n: &Target) -> AppResult<()> {
    let rows=sqlx::query("SELECT * FROM ai_organization WHERE owner_id=? AND note_id=? AND state IN ('queued','generating','ready')").bind(owner).bind(note).fetch_all(&mut *c).await.map_err(db)?;
    for r in rows {
        let stale = r.try_get::<i64, _>("input_revision").map_err(db)? != n.revision
            || r.try_get::<String, _>("input_hash").map_err(db)? != hash(&n.content)
            || !valid_settings(c, &r).await?
            || !valid_model(c, &r).await?;
        if stale {
            sqlx::query("UPDATE ai_organization SET state='stale',version=version+1,error='Note, settings or model changed.' WHERE id=?").bind(r.try_get::<String,_>("id").map_err(db)?).execute(&mut *c).await.map_err(db)?;
        }
    }
    sqlx::query("UPDATE ai_organization SET state=CASE WHEN state='generating' THEN 'unknown' ELSE 'failed' END,version=version+1,error=CASE WHEN state='generating' THEN 'Generation interrupted; retry may incur another charge.' ELSE 'Task exhausted before dispatch. Generate again.' END WHERE owner_id=? AND note_id=? AND ((state='generating' AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.id=ai_organization.job_id AND j.state='running' AND j.lease_expires_at>?)) OR (state='queued' AND EXISTS(SELECT 1 FROM jobs j WHERE j.id=ai_organization.job_id AND j.state='dead')))")
        .bind(owner).bind(note).bind(now()).execute(&mut *c).await.map_err(db)?;
    Ok(())
}

/// A durable dispatch checkpoint. Call the model once, then publish with the same lease.
pub struct Dispatch {
    pub id: Uuid,
    pub content: String,
    pub options: OrganizationOptions,
    pub resolved: crate::ai::catalog::ResolvedModel,
}
impl Repository {
    /// Returns no dispatch for stale, duplicate, limited, or unfenced work. A replay
    /// of an already dispatched job becomes unknown and is never silently resent.
    pub async fn claim(&self, job: &crate::jobs::ClaimedJob) -> AppResult<Option<Dispatch>> {
        if job.kind != "organization.generate" || job.payload_version != 1 {
            return Err(AppError::InvalidInput("invalid organization job".into()));
        }
        let id = job
            .payload
            .get("id")
            .and_then(|v| v.as_str())
            .and_then(|v| Uuid::parse_str(v).ok())
            .ok_or_else(|| AppError::InvalidInput("invalid organization id".into()))?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        if !live_lease(&mut tx, job).await? {
            return Ok(None);
        }
        let Some(r) = sqlx::query("SELECT * FROM ai_organization WHERE id=? AND job_id=?")
            .bind(id.to_string())
            .bind(job.id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
        else {
            return Ok(None);
        };
        let state: String = r.try_get("state").map_err(db)?;
        if state == "generating" {
            terminal(
                &mut tx,
                id,
                "unknown",
                "Generation interrupted; retry may incur another charge.",
            )
            .await?;
            tx.commit().await.map_err(db)?;
            return Ok(None);
        }
        if state != "queued" {
            return Ok(None);
        }
        let owner: i32 = r.try_get("owner_id").map_err(db)?;
        let note: i32 = r.try_get("note_id").map_err(db)?;
        let n = match target(&mut tx, owner, note).await {
            Ok(n) => n,
            Err(AppError::NotFound(_)) => {
                terminal(&mut tx, id, "stale", "Note changed.").await?;
                tx.commit().await.map_err(db)?;
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if n.revision != r.try_get::<i64, _>("input_revision").map_err(db)?
            || hash(&n.content) != r.try_get::<String, _>("input_hash").map_err(db)?
            || !valid_settings(&mut tx, &r).await?
        {
            terminal(&mut tx, id, "stale", "Note or settings changed.").await?;
            tx.commit().await.map_err(db)?;
            return Ok(None);
        }
        let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_organization_dispatches d JOIN jobs j ON j.id=d.job_id WHERE d.owner_id=? AND d.id<>? AND j.state='running' AND j.lease_expires_at>?)").bind(owner).bind(id.to_string()).bind(now()).fetch_one(&mut *tx).await.map_err(db)?;
        let calls: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ai_organization_dispatches WHERE owner_id=? AND dispatched_at>?",
        )
        .bind(owner)
        .bind(now() - 3600000)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if busy || calls >= 60 {
            terminal(
                &mut tx,
                id,
                "skipped",
                "Organization dispatch limit reached. Try again later.",
            )
            .await?;
            tx.commit().await.map_err(db)?;
            return Ok(None);
        }
        let requested = r
            .try_get::<Option<String>, _>("requested_model")
            .map_err(db)?
            .map(|v| Uuid::parse_str(&v).map_err(|_| conflict()))
            .transpose()?;
        let resolved = match super::super::catalog::load_on(&mut tx)
            .await
            .and_then(|c| crate::ai::catalog::resolve(&c, AiFeature::Writing, requested))
        {
            Ok(v) => v,
            Err(_) => {
                terminal(&mut tx, id, "failed", "Configured AI model is unavailable.").await?;
                tx.commit().await.map_err(db)?;
                return Ok(None);
            }
        };
        let options = serde_json::from_str(&r.try_get::<String, _>("options").map_err(db)?)
            .map_err(|_| conflict())?;
        if crate::organization::request::build_request(&resolved, n.content.clone(), options)
            .is_err()
        {
            terminal(
                &mut tx,
                id,
                "failed",
                "Note exceeds model context budget. Content was not sent or truncated.",
            )
            .await?;
            tx.commit().await.map_err(db)?;
            return Ok(None);
        }
        let snapshot = serde_json::to_string(&resolved.selection).map_err(|_| conflict())?;
        sqlx::query("UPDATE ai_organization SET state='generating',version=version+1,model=?,dispatched_at=? WHERE id=?").bind(snapshot).bind(now()).bind(id.to_string()).execute(&mut *tx).await.map_err(db)?;
        sqlx::query("INSERT INTO ai_organization_dispatches(id,owner_id,job_id,dispatched_at) VALUES(?,?,?,?) ON CONFLICT DO NOTHING").bind(id.to_string()).bind(owner).bind(job.id).bind(now()).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(Some(Dispatch {
            id,
            content: n.content,
            options,
            resolved,
        }))
    }
    /// Rechecks live authority while network IO is outstanding. Publication repeats
    /// these checks inside its own transaction; this probe never grants authority.
    pub(crate) async fn dispatch_live(
        &self,
        job: &crate::jobs::ClaimedJob,
        id: Uuid,
    ) -> AppResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        if !live_lease(&mut tx, job).await? {
            return Ok(false);
        }
        let row = sqlx::query(
            "SELECT * FROM ai_organization WHERE id=? AND job_id=? AND state='generating'",
        )
        .bind(id.to_string())
        .bind(job.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some(row) = row else {
            return Ok(false);
        };
        let note = match target(
            &mut tx,
            row.try_get("owner_id").map_err(db)?,
            row.try_get("note_id").map_err(db)?,
        )
        .await
        {
            Ok(note) => note,
            Err(AppError::NotFound(_)) => return Ok(false),
            Err(e) => return Err(e),
        };
        Ok(
            note.revision == row.try_get::<i64, _>("input_revision").map_err(db)?
                && hash(&note.content) == row.try_get::<String, _>("input_hash").map_err(db)?
                && valid_settings(&mut tx, &row).await?
                && valid_model(&mut tx, &row).await?,
        )
    }
    /// Publish bounded model output, or a classified failure, under the original
    /// job lease and snapshot. `None` output is an ambiguous/unknown outcome.
    pub async fn publish(
        &self,
        job: &crate::jobs::ClaimedJob,
        id: Uuid,
        output: Option<&str>,
        failure: Option<&str>,
    ) -> AppResult<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        if !live_lease(&mut tx, job).await? {
            return Ok(());
        }
        let Some(r) = sqlx::query(
            "SELECT * FROM ai_organization WHERE id=? AND job_id=? AND state='generating'",
        )
        .bind(id.to_string())
        .bind(job.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        else {
            return Ok(());
        };
        let target = target(
            &mut tx,
            r.try_get("owner_id").map_err(db)?,
            r.try_get("note_id").map_err(db)?,
        )
        .await;
        let valid = match target {
            Ok(n) => {
                n.revision == r.try_get::<i64, _>("input_revision").map_err(db)?
                    && hash(&n.content) == r.try_get::<String, _>("input_hash").map_err(db)?
                    && valid_settings(&mut tx, &r).await?
                    && valid_model(&mut tx, &r).await?
            }
            Err(AppError::NotFound(_)) => false,
            Err(e) => return Err(e),
        };
        let options = serde_json::from_str(&r.try_get::<String, _>("options").map_err(db)?)
            .map_err(|_| conflict())?;
        let (state, result, error) = if !valid {
            ("stale", None, Some("Note, settings or model changed."))
        } else if let Some(error) = failure {
            ("failed", None, Some(error))
        } else if let Some(output) = output {
            match parse_result(output, options) {
                Ok(result) => (
                    if result.tags.is_empty() && result.summary.is_empty() {
                        "empty"
                    } else {
                        "ready"
                    },
                    Some(serde_json::to_string(&result).map_err(|_| conflict())?),
                    None,
                ),
                Err(_) => (
                    "failed",
                    None,
                    Some("Model returned invalid organization JSON."),
                ),
            }
        } else {
            (
                "unknown",
                None,
                Some("Generation outcome unknown; retry may incur another charge."),
            )
        };
        sqlx::query("UPDATE ai_organization SET state=?,result=?,error=?,version=version+1 WHERE id=? AND state='generating'").bind(state).bind(result).bind(error).bind(id.to_string()).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }
}
async fn live_lease(c: &mut SqliteConnection, job: &crate::jobs::ClaimedJob) -> AppResult<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=? AND state='running' AND lock_token=? AND lease_generation=? AND lease_expires_at>?)").bind(job.id).bind(job.lock_token.to_string()).bind(job.lease_generation).bind(now()).fetch_one(c).await.map_err(db)
}
async fn terminal(c: &mut SqliteConnection, id: Uuid, state: &str, error: &str) -> AppResult<()> {
    sqlx::query("UPDATE ai_organization SET state=?,error=?,version=version+1 WHERE id=?")
        .bind(state)
        .bind(error)
        .bind(id.to_string())
        .execute(c)
        .await
        .map_err(db)?;
    Ok(())
}
