//! Owner-only tools. Local note effects and successful receipts share one SQL transaction.
use super::journal::{finish_step_on, step_on};
use crate::sqlite::conversations::{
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
use sqlx::SqlitePool;
use uuid::Uuid;
pub struct SqliteAgentNoteTools {
    pub(super) pool: SqlitePool,
}
fn id(value: i64) -> AppResult<i64> {
    Some(value)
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
impl SqliteAgentNoteTools {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
    pub async fn prepare_target(&self, owner: i64, note: i64) -> AppResult<AgentNoteTarget> {
        let mut tx = begin_bounded(&self.pool).await?;
        let row:Option<(Option<String>,i64)>=sqlx::query_as("SELECT CASE WHEN length(CAST(content AS BLOB))<=12288 THEN content ELSE NULL END,\"updatedAt\" FROM notes WHERE id=?1 AND \"accountId\"=?2 AND NOT \"isRecycle\"").bind(id(note)?).bind(id(owner)?).fetch_optional(&mut *tx).await.map_err(db)?;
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
                let content:Option<String>=sqlx::query_scalar("SELECT substr(content,?3,?4) FROM notes WHERE id=?1 AND \"accountId\"=?2 AND NOT \"isRecycle\"").bind(id(note)?).bind(owner).bind(start).bind(limit as i32+1).fetch_optional(&mut *tx).await.map_err(db)?;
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
                let rows:Vec<(i64,String)>=sqlx::query_as("SELECT id,substr(content,1,240) FROM notes WHERE \"accountId\"=?1 AND NOT \"isRecycle\" AND content LIKE ?2 ESCAPE '\\' ORDER BY \"updatedAt\" DESC,id DESC LIMIT ?3").bind(owner).bind(&pattern).bind(limit).fetch_all(&mut *tx).await.map_err(db)?;
                let ids = rows.iter().map(|x| x.0).collect();
                let results:Vec<_>=rows.into_iter().map(|(note_id,excerpt)|serde_json::json!({"note_id":note_id,"excerpt":excerpt})).collect();
                let tags:Vec<(i64,String)>=sqlx::query_as("SELECT id,name FROM tag WHERE \"accountId\"=?1 AND name LIKE ?2 ESCAPE '\\' ORDER BY name,id LIMIT 11").bind(owner).bind(&pattern).fetch_all(&mut *tx).await.map_err(db)?;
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
        let owned:Option<String>=sqlx::query_scalar("SELECT r.id FROM ai_runs r JOIN ai_agent_runs a ON a.run_id=r.id WHERE r.id=?1 AND r.account_id=?2 AND r.lease_token=?3").bind(lease.run_id.to_string()).bind(owner).bind(lease.token.to_string()).fetch_optional(&mut *tx).await.map_err(db)?;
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
        // The approved step must still be the immutable tool selected for this run.
        let definitions: sqlx::types::Json<Vec<blinko_core::domain::agent::AgentToolDefinition>> =
            sqlx::query_scalar("SELECT tools FROM ai_agent_runs WHERE run_id=?1")
                .bind(lease.run_id.to_string())
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if !definitions.0.iter().any(|d| {
            d.alias == step.alias
                && d.name == step.name
                && d.source == step.source
                && d.effect == step.effect
        }) {
            return Err(conflict());
        }
        validate_builtin_arguments(&step.name, &step.arguments)?;
        let live: bool = sqlx::query_scalar(
            "SELECT approval_expires_at>CAST((julianday('now')-2440587.5)*86400000 AS INTEGER) FROM ai_agent_steps WHERE id=?1",
        )
        .bind(step_id.to_string())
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
        sqlx::query("UPDATE ai_agent_steps SET state='executing',version=version+1 WHERE id=?1")
            .bind(step_id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let saved = match step.name.as_str() {
            "notes.create" => {
                crate::sqlite::notes::create_in_transaction(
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
                let target = step.target_snapshot.as_ref().ok_or_else(conflict)?;
                if step.arguments["note_id"].as_i64() != Some(target.note_id) {
                    return Err(conflict());
                }
                let current:Option<(String,i64)>=sqlx::query_as("SELECT content,\"updatedAt\" FROM notes WHERE id=?1 AND \"accountId\"=?2 AND NOT \"isRecycle\"").bind(id(target.note_id)?).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
                let (before, updated) = current.ok_or_else(conflict)?;
                if before.len() > 12288
                    || hash(&before) != target.content_hash
                    || updated != target.updated_at_millis
                {
                    return Err(conflict());
                }
                crate::sqlite::notes::update_in_transaction(
                    &mut tx,
                    owner,
                    target.note_id,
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
impl blinko_core::ports::agent::AgentNoteToolRepository for SqliteAgentNoteTools {
    async fn prepare_target(&self, owner: i64, note_id: i64) -> AppResult<AgentNoteTarget> {
        SqliteAgentNoteTools::prepare_target(self, owner, note_id).await
    }
    async fn read(
        &self,
        owner: i64,
        name: &str,
        args: &serde_json::Value,
    ) -> AppResult<AgentToolOutcome> {
        SqliteAgentNoteTools::read(self, owner, name, args).await
    }
    async fn execute_approved(
        &self,
        owner: i64,
        lease: &RunLease,
        step_id: Uuid,
    ) -> AppResult<AgentStep> {
        SqliteAgentNoteTools::execute_approved(self, owner, lease, step_id).await
    }
}
