//! Owner-only tools. Local note effects and successful receipts share one SQL transaction.
use super::journal::{finish_step_on, step_on};
use crate::conversations::{
    repository::{conflict, db, missing},
    runs::{begin_bounded, lock},
};
use blinko_core::{
    AppError, AppResult,
    application::agent::tools::validate_builtin_arguments,
    domain::{
        agent::{ToolEffect, ToolSource},
        agent_execution::*,
        conversations::RunLease,
        note::{NewNote, NotePatch, NoteRelations},
    },
};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;
pub struct PostgresAgentNoteTools {
    pub(super) pool: PgPool,
}
fn id(value: i64) -> AppResult<i32> {
    i32::try_from(value)
        .ok()
        .filter(|x| *x > 0)
        .ok_or_else(|| AppError::InvalidInput("Invalid note or account ID".into()))
}
fn hash(content: &str) -> String {
    format!("{:x}", Sha256::digest(content.as_bytes()))
}
fn outcome(value: serde_json::Value, sources: Vec<i64>) -> AppResult<AgentToolOutcome> {
    let content = value.to_string();
    if content.len() > 65536 {
        return Err(AppError::InvalidInput(
            "Agent note result exceeds limit".into(),
        ));
    }
    Ok(AgentToolOutcome {
        content,
        is_error: false,
        certainty: OutcomeCertainty::Known,
        source_note_ids: sources,
    })
}
impl PostgresAgentNoteTools {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn prepare_target(&self, owner: i64, note: i64) -> AppResult<AgentNoteTarget> {
        let mut tx = begin_bounded(&self.pool).await?;
        let row:Option<(Option<String>,i64)>=sqlx::query_as("SELECT CASE WHEN octet_length(content)<=12288 THEN content ELSE NULL END,(EXTRACT(EPOCH FROM \"updatedAt\")*1000)::bigint FROM notes WHERE id=$1 AND \"accountId\"=$2 AND NOT \"isRecycle\"").bind(id(note)?).bind(id(owner)?).fetch_optional(&mut *tx).await.map_err(db)?;
        let (content, updated_at_millis) = row.ok_or_else(missing)?;
        let content = content.ok_or_else(|| {
            AppError::InvalidInput("Note is too large for an Agent body edit".into())
        })?;
        tx.commit().await.map_err(db)?;
        Ok(AgentNoteTarget {
            note_id: note,
            content_hash: hash(&content),
            content,
            updated_at_millis,
        })
    }
    pub async fn read(
        &self,
        owner: i64,
        name: &str,
        args: &serde_json::Value,
    ) -> AppResult<AgentToolOutcome> {
        validate_builtin_arguments(name, args)?;
        if matches!(name, "notes.summarize_range" | "notes.stats") {
            let filter = serde_json::from_value(args.clone())
                .map_err(|_| AppError::InvalidInput("Invalid note range".into()))?;
            return if name == "notes.stats" {
                self.stats(owner, &filter).await
            } else {
                self.summarize_range(owner, &filter).await
            };
        }
        let owner = id(owner)?;
        let mut tx = begin_bounded(&self.pool).await?;
        let result = match name {
            "notes.get" => {
                let note = args["note_id"].as_i64().ok_or_else(conflict)?;
                let offset = args
                    .get("offset")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let offset = i32::try_from(offset)
                    .map_err(|_| AppError::InvalidInput("Note offset is too large".into()))?;
                let limit = args
                    .get("limit")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(4000) as usize;
                let start = offset.checked_add(1).ok_or_else(conflict)?;
                let content:Option<String>=sqlx::query_scalar("SELECT substring(content FROM $3 FOR $4) FROM notes WHERE id=$1 AND \"accountId\"=$2 AND NOT \"isRecycle\"").bind(id(note)?).bind(owner).bind(start).bind(limit as i32+1).fetch_optional(&mut *tx).await.map_err(db)?;
                let content = content.ok_or_else(missing)?;
                let has_more = content.chars().count() > limit;
                let content: String = content.chars().take(limit).collect();
                let next = if has_more {
                    Some(offset as u64 + limit as u64)
                } else {
                    None
                };
                outcome(
                    serde_json::json!({"note_id":note,"content":content,"offset":offset,"next_offset":next,"has_more":has_more}),
                    vec![note],
                )
            }
            "notes.search" => {
                let query = args["query"].as_str().ok_or_else(conflict)?;
                let limit = args
                    .get("limit")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(10) as i64;
                let pattern = format!(
                    "%{}%",
                    query
                        .replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                );
                let rows:Vec<(i32,String)>=sqlx::query_as("SELECT id,substring(content FROM 1 FOR 240) FROM notes WHERE \"accountId\"=$1 AND NOT \"isRecycle\" AND content ILIKE $2 ORDER BY \"updatedAt\" DESC,id DESC LIMIT $3").bind(owner).bind(&pattern).bind(limit).fetch_all(&mut *tx).await.map_err(db)?;
                let ids = rows.iter().map(|x| i64::from(x.0)).collect();
                let results:Vec<_>=rows.into_iter().map(|(note_id,excerpt)|serde_json::json!({"note_id":note_id,"excerpt":excerpt})).collect();
                let tags:Vec<(i32,String)>=sqlx::query_as("SELECT id,name FROM tag WHERE \"accountId\"=$1 AND name ILIKE $2 ORDER BY name,id LIMIT 11").bind(owner).bind(&pattern).fetch_all(&mut *tx).await.map_err(db)?;
                let tags_more = tags.len() > 10;
                let tag_matches: Vec<_> = tags
                    .into_iter()
                    .take(10)
                    .map(|(id, name)| serde_json::json!({"id":id,"name":name}))
                    .collect();
                outcome(
                    serde_json::json!({"results":results,"limit":limit,"tag_matches":tag_matches,"tag_matches_more":tags_more}),
                    ids,
                )
            }
            _ => Err(AppError::InvalidInput("Tool is not a note read".into())),
        }?;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }

    pub async fn execute_approved(
        &self,
        owner: i64,
        lease: &RunLease,
        step_id: Uuid,
    ) -> AppResult<AgentStep> {
        let mut tx = begin_bounded(&self.pool).await?;
        // Lock even a terminal run to return an already-committed receipt safely.
        let owned:Option<Uuid>=sqlx::query_scalar("SELECT r.id FROM ai_runs r JOIN ai_agent_runs a ON a.run_id=r.id WHERE r.id=$1 AND r.account_id=$2 AND r.lease_token=$3 FOR UPDATE OF r").bind(lease.run_id).bind(owner).bind(lease.token).fetch_optional(&mut *tx).await.map_err(db)?;
        owned.ok_or_else(missing)?;
        let step = step_on(&mut tx, lease.run_id, step_id).await?;
        if step.source != ToolSource::Builtin || step.effect != ToolEffect::ConfirmLocalWrite {
            return Err(conflict());
        }
        if step.state == AgentStepState::Succeeded {
            tx.commit().await.map_err(db)?;
            return Ok(step);
        }
        lock(&mut tx, lease).await?;
        if step.state != AgentStepState::Approved {
            return Err(conflict());
        }
        validate_builtin_arguments(&step.name, &step.arguments)?;
        let live: bool = sqlx::query_scalar(
            "SELECT approval_expires_at>clock_timestamp() FROM ai_agent_steps WHERE id=$1",
        )
        .bind(step_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !live {
            return Err(conflict());
        }
        let owner = id(owner)?;
        let content = step.arguments["content"]
            .as_str()
            .ok_or_else(conflict)?
            .to_owned();
        sqlx::query("UPDATE ai_agent_steps SET state='executing',version=version+1 WHERE id=$1")
            .bind(step_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let saved = match step.name.as_str() {
            "notes.create" => {
                crate::notes::create_in_transaction(
                    &mut tx,
                    owner,
                    &NewNote {
                        content,
                        ..Default::default()
                    },
                    &NoteRelations::default(),
                )
                .await?
            }
            "notes.update_content" => {
                sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
                crate::tags::serialize_save(&mut tx, owner).await?;
                let target = step.target_snapshot.as_ref().ok_or_else(conflict)?;
                if step.arguments["note_id"].as_i64() != Some(target.note_id) {
                    return Err(conflict());
                }
                let current:Option<(String,i64)>=sqlx::query_as("SELECT content,(EXTRACT(EPOCH FROM \"updatedAt\")*1000)::bigint FROM notes WHERE id=$1 AND \"accountId\"=$2 AND NOT \"isRecycle\" FOR UPDATE").bind(id(target.note_id)?).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
                let (before, updated) = current.ok_or_else(conflict)?;
                if before.len() > 12288
                    || hash(&before) != target.content_hash
                    || updated != target.updated_at_millis
                {
                    return Err(conflict());
                }
                crate::notes::update_in_transaction(
                    &mut tx,
                    owner,
                    id(target.note_id)?,
                    &NotePatch {
                        content: Some(content),
                        ..Default::default()
                    },
                    &NoteRelations::default(),
                )
                .await?
                .ok_or_else(conflict)?
            }
            _ => return Err(conflict()),
        };
        let result = outcome(
            serde_json::json!({"note_id":saved.id,"saved":true,"created_at_millis":saved.created_at_millis,"updated_at_millis":saved.updated_at_millis}),
            vec![saved.id],
        )?;
        let step = finish_step_on(&mut tx, &step, &result).await?;
        tx.commit().await.map_err(db)?;
        Ok(step)
    }
}

#[async_trait::async_trait]
impl blinko_core::ports::agent::AgentNoteToolRepository for PostgresAgentNoteTools {
    async fn prepare_target(&self, owner: i64, note_id: i64) -> AppResult<AgentNoteTarget> {
        PostgresAgentNoteTools::prepare_target(self, owner, note_id).await
    }
    async fn read(
        &self,
        owner: i64,
        name: &str,
        args: &serde_json::Value,
    ) -> AppResult<AgentToolOutcome> {
        PostgresAgentNoteTools::read(self, owner, name, args).await
    }
    async fn execute_approved(
        &self,
        owner: i64,
        lease: &RunLease,
        step_id: Uuid,
    ) -> AppResult<AgentStep> {
        PostgresAgentNoteTools::execute_approved(self, owner, lease, step_id).await
    }
}
