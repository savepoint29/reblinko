//! Journal mutations lock the run before its steps. Decisions never execute tools.
use super::SqliteAgentRepository;
use super::repository::{decode, step_select};
use crate::sqlite::conversations::{
    repository::{conflict, db, missing},
    runs::{begin_bounded, live_on, lock, lock_identity},
};
use blinko_core::{
    AppError, AppResult,
    domain::{
        agent::{AgentRound, ToolEffect},
        agent_execution::*,
        conversations::RunLease,
    },
};
use sqlx::{Sqlite, Transaction};
use uuid::Uuid;

pub(crate) async fn step_on(
    tx: &mut Transaction<'_, Sqlite>,
    run: Uuid,
    id: Uuid,
) -> AppResult<AgentStep> {
    let value: Option<sqlx::types::Json<serde_json::Value>> =
        sqlx::query_scalar(&format!("{} WHERE run_id=?1 AND id=?2", step_select()))
            .bind(run.to_string())
            .bind(id.to_string())
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?;
    decode(value.ok_or_else(missing)?)
}
impl SqliteAgentRepository {
    pub async fn begin_model_round(&self, lease: &RunLease) -> AppResult<u8> {
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, lease).await?;
        let value:Option<i32>=sqlx::query_scalar("UPDATE ai_agent_runs SET model_rounds=model_rounds+1,phase='model' WHERE run_id=?1 AND model_rounds<6 AND NOT EXISTS(SELECT 1 FROM ai_agent_steps WHERE run_id=?1 AND state IN ('proposed','awaiting_approval','awaiting_answer','approved','executing')) RETURNING model_rounds").bind(lease.run_id.to_string()).fetch_optional(&mut *tx).await.map_err(db)?;
        let round = value.ok_or_else(conflict)? as u8;
        tx.commit().await.map_err(db)?;
        Ok(round)
    }
    pub async fn record_round(
        &self,
        lease: &RunLease,
        index: u8,
        response: AgentRound,
        calls: Vec<PreparedAgentCall>,
    ) -> AppResult<Vec<AgentStep>> {
        if calls.len() > 8
            || calls.len() != response.calls.len()
            || calls.iter().zip(&response.calls).any(|(p, c)| p.call != *c)
        {
            return Err(conflict());
        }
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, lease).await?;
        let row: Option<(i32, i32, sqlx::types::Json<serde_json::Value>)> = sqlx::query_as(
            "SELECT model_rounds,tool_calls,tools FROM ai_agent_runs WHERE run_id=?1",
        )
        .bind(lease.run_id.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let (round, count, definitions) = row.ok_or_else(missing)?;
        let definitions: Vec<blinko_core::domain::agent::AgentToolDefinition> =
            decode(definitions)?;
        if round != i32::from(index)
            || count + calls.len() as i32 > 8
            || calls.iter().any(|p| !definitions.contains(&p.definition))
        {
            return Err(conflict());
        }
        let questions = calls
            .iter()
            .filter(|p| p.definition.effect == ToolEffect::AskUser)
            .count();
        if questions > 0 {
            let previous: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM ai_agent_steps WHERE run_id=?1 AND effect='ask_user'",
            )
            .bind(lease.run_id.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
            if calls.len() != 1 || previous >= 2 {
                return Err(conflict());
            }
            let question: blinko_core::domain::insights::AgentQuestion =
                serde_json::from_value(calls[0].call.arguments.clone()).map_err(db)?;
            question.validate()?;
        }
        sqlx::query("INSERT INTO ai_agent_rounds(run_id,round,response) VALUES(?1,?2,?3)")
            .bind(lease.run_id.to_string())
            .bind(i32::from(index))
            .bind(sqlx::types::Json(response))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let mut steps = Vec::new();
        for (offset, prepared) in calls.iter().enumerate() {
            if !prepared.call.arguments.is_object()
                || prepared.call.arguments.to_string().len() > 16384
            {
                return Err(conflict());
            }
            let effect = serde_json::to_value(&prepared.definition.effect).map_err(db)?;
            let state = if prepared.definition.effect == ToolEffect::Read {
                "proposed"
            } else if prepared.definition.effect == ToolEffect::AskUser {
                "awaiting_answer"
            } else {
                "awaiting_approval"
            };
            let value: sqlx::types::Json<serde_json::Value>=sqlx::query_scalar(&format!("INSERT INTO ai_agent_steps(id,run_id,sequence,round,call_id,alias,name,source,effect,arguments,target_snapshot,state,approval_expires_at) SELECT ?1,r.id,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,min(CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)+120000,r.created_at+300000) FROM ai_runs r WHERE r.id=?2 RETURNING {}", super::repository::STEP_JSON)).bind(Uuid::new_v4().to_string()).bind(lease.run_id.to_string()).bind(i64::from(count)+offset as i64+1).bind(i32::from(index)).bind(&prepared.call.id).bind(&prepared.call.name).bind(&prepared.definition.name).bind(sqlx::types::Json(&prepared.definition.source)).bind(effect.as_str().ok_or_else(conflict)?).bind(sqlx::types::Json(&prepared.call.arguments)).bind(sqlx::types::Json(&prepared.target_snapshot)).bind(state).fetch_one(&mut *tx).await.map_err(db)?;
            steps.push(decode(value)?);
        }
        let phase = if questions > 0 {
            "awaiting_answer"
        } else if calls
            .iter()
            .any(|p| p.definition.effect != ToolEffect::Read)
        {
            "awaiting_approval"
        } else if calls.is_empty() {
            "finished"
        } else {
            "tool"
        };
        sqlx::query("UPDATE ai_agent_runs SET tool_calls=tool_calls+?2,phase=?3 WHERE run_id=?1")
            .bind(lease.run_id.to_string())
            .bind(calls.len() as i32)
            .bind(phase)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(steps)
    }
    pub async fn reserve_step(
        &self,
        lease: &RunLease,
        id: Uuid,
        version: i64,
    ) -> AppResult<AgentStep> {
        let mut tx = begin_bounded(&self.pool).await?;
        let step = reserve_step_on(&mut tx, lease, id, version).await?;
        tx.commit().await.map_err(db)?;
        Ok(step)
    }
    pub async fn decide(
        &self,
        owner: i64,
        id: Uuid,
        version: i64,
        decision: AgentDecision,
    ) -> AppResult<AgentStep> {
        let mut tx = begin_bounded(&self.pool).await?;
        let run:Option<String>=sqlx::query_scalar("SELECT s.run_id FROM ai_agent_steps s JOIN ai_runs r ON r.id=s.run_id WHERE s.id=?1 AND r.account_id=?2").bind(id.to_string()).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        let run = Uuid::parse_str(&run.ok_or_else(missing)?).map_err(db)?;
        lock_identity(&mut tx, run).await?;
        if !live_on(&mut tx, run, None).await? {
            return Err(conflict());
        }
        let step = step_on(&mut tx, run, id).await?;
        if step.version != version || step.state != AgentStepState::AwaitingApproval {
            return Err(conflict());
        }
        let state = if decision == AgentDecision::Approve {
            "approved"
        } else {
            "denied"
        };
        let denied = AgentToolOutcome {
            content: "User declined this tool call".into(),
            is_error: true,
            certainty: OutcomeCertainty::Known,
            source_note_ids: vec![],
        };
        let result = if decision == AgentDecision::Deny {
            Some(serde_json::to_value(&denied).map_err(db)?)
        } else {
            None
        };
        let value:Option<sqlx::types::Json<serde_json::Value>>=sqlx::query_scalar(&format!("UPDATE ai_agent_steps SET state=?2,version=version+1,result=?3 WHERE id=?1 AND approval_expires_at>CAST((julianday('now')-2440587.5)*86400000 AS INTEGER) RETURNING {}", super::repository::STEP_JSON)).bind(id.to_string()).bind(state).bind(result.map(sqlx::types::Json)).fetch_optional(&mut *tx).await.map_err(db)?;
        let step = decode(value.ok_or_else(conflict)?)?;
        if decision == AgentDecision::Deny {
            append_result_on(&mut tx, &step, &denied).await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(step)
    }
    pub async fn steps(&self, owner: i64, run: Uuid) -> AppResult<Vec<AgentStep>> {
        self.get_run(owner, run).await?;
        let values: Vec<sqlx::types::Json<serde_json::Value>> = sqlx::query_scalar(&format!(
            "{} WHERE run_id=?1 ORDER BY sequence LIMIT 8",
            step_select()
        ))
        .bind(run.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut steps: Vec<AgentStep> = values.into_iter().map(decode).collect::<AppResult<_>>()?;
        let dependencies = |step: &AgentStep| {
            let mut ids = step
                .result
                .as_ref()
                .map(|r| r.source_note_ids.clone())
                .unwrap_or_default();
            if let Some(target) = &step.target_snapshot {
                ids.push(target.note_id);
            }
            if step.source == blinko_core::domain::agent::ToolSource::Builtin
                && matches!(step.name.as_str(), "notes.get" | "notes.update_content")
                && let Some(id) = step
                    .arguments
                    .get("note_id")
                    .and_then(serde_json::Value::as_i64)
            {
                ids.push(id);
            }
            ids
        };
        let ids: Vec<i64> = steps.iter().flat_map(dependencies).collect();
        let mut live = Vec::new();
        for id in ids {
            let found: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM notes WHERE id=?1 AND \"accountId\"=?2 AND \"isRecycle\"=0",
            )
            .bind(id)
            .bind(owner)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;
            if let Some(id) = found {
                live.push(id);
            }
        }
        let insight_unavailable = self.insight_status(owner, run).await? == "unavailable";
        for step in &mut steps {
            if (insight_unavailable
                && !(step.name == "notes.stats"
                    && matches!(step.source, blinko_core::domain::agent::ToolSource::Builtin)))
                || dependencies(step).iter().any(|id| !live.contains(id))
            {
                step.target_snapshot = None;
                step.arguments = serde_json::json!({"source_unavailable":true});
                if let Some(result) = &mut step.result {
                    result.content = serde_json::json!({"source_unavailable":true}).to_string();
                    result.source_note_ids.clear();
                }
            }
        }
        Ok(steps)
    }
    pub async fn set_phase(&self, lease: &RunLease, phase: AgentPhase) -> AppResult<()> {
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, lease).await?;
        let phase = serde_json::to_value(phase).map_err(db)?;
        sqlx::query("UPDATE ai_agent_runs SET phase=?2 WHERE run_id=?1")
            .bind(lease.run_id.to_string())
            .bind(phase.as_str().ok_or_else(conflict)?)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub async fn finish_step(
        &self,
        lease: &RunLease,
        id: Uuid,
        outcome: AgentToolOutcome,
    ) -> AppResult<AgentStep> {
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, lease).await?;
        let step = step_on(&mut tx, lease.run_id, id).await?;
        if step.state != AgentStepState::Executing {
            return Err(conflict());
        }
        let updated = finish_step_on(&mut tx, &step, &outcome).await?;
        tx.commit().await.map_err(db)?;
        Ok(updated)
    }
}
pub(crate) async fn finish_step_on(
    tx: &mut Transaction<'_, Sqlite>,
    step: &AgentStep,
    outcome: &AgentToolOutcome,
) -> AppResult<AgentStep> {
    if outcome.content.len() > 65536
        || outcome.source_note_ids.len()
            > if step.name == "notes.summarize_range" {
                1000
            } else {
                10
            }
    {
        return Err(AppError::InvalidInput(
            "Agent tool result exceeds limit".into(),
        ));
    }
    if step.name == "notes.summarize_range" && !outcome.is_error {
        let material: serde_json::Value = serde_json::from_str(&outcome.content).map_err(db)?;
        let notes = material["notes"].as_array().ok_or_else(conflict)?;
        let ids: Vec<i64> = notes
            .iter()
            .map(|n| n["note_id"].as_i64().ok_or_else(conflict))
            .collect::<AppResult<_>>()?;
        if ids != outcome.source_note_ids || notes.len() > 1000 || material["complete"] != true {
            return Err(conflict());
        }
        for (id, note) in ids.iter().zip(notes) {
            let revision = note["revision"].as_i64().ok_or_else(conflict)?;
            sqlx::query("INSERT INTO ai_agent_insight_sources(run_id,note_id,revision) VALUES(?1,?2,?3) ON CONFLICT DO NOTHING").bind(step.run_id.to_string()).bind(id).bind(revision).execute(&mut **tx).await.map_err(db)?;
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM ai_agent_insight_sources WHERE run_id=?1")
                .bind(step.run_id.to_string())
                .fetch_one(&mut **tx)
                .await
                .map_err(db)?;
        if count > 8000 {
            return Err(conflict());
        }
    }
    let state = if outcome.certainty == OutcomeCertainty::Unknown {
        "outcome_unknown"
    } else if outcome.is_error {
        "failed"
    } else {
        "succeeded"
    };
    let value: sqlx::types::Json<serde_json::Value> = sqlx::query_scalar(&format!(
        "UPDATE ai_agent_steps SET state=?2,result=?3,version=version+1 WHERE id=?1 RETURNING {}",
        super::repository::STEP_JSON
    ))
    .bind(step.id.to_string())
    .bind(state)
    .bind(sqlx::types::Json(outcome))
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    append_result_on(tx, step, outcome).await?;
    decode(value)
}
pub(super) async fn append_result_on(
    tx: &mut Transaction<'_, Sqlite>,
    step: &AgentStep,
    outcome: &AgentToolOutcome,
) -> AppResult<()> {
    let result = serde_json::json!({"call_id":step.call_id,"outcome":outcome});
    sqlx::query("UPDATE ai_agent_rounds SET results=json_insert(results,'$[#]',json(?3)) WHERE run_id=?1 AND round=?2")
        .bind(step.run_id.to_string())
        .bind(i32::from(step.round))
         .bind(sqlx::types::Json(result))
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    Ok(())
}

#[async_trait::async_trait]
impl blinko_core::ports::agent::AgentExecutionRepository for SqliteAgentRepository {
    async fn answer_question(
        &self,
        owner: i64,
        step_id: uuid::Uuid,
        input: blinko_core::domain::insights::AgentAnswerInput,
    ) -> blinko_core::AppResult<blinko_core::domain::agent_execution::AgentStep> {
        SqliteAgentRepository::answer_question(self, owner, step_id, input).await
    }
    async fn create_conversation(
        &self,
        owner: i64,
        title: String,
    ) -> blinko_core::AppResult<blinko_core::domain::conversations::Conversation> {
        SqliteAgentRepository::create_conversation(self, owner, title).await
    }
    async fn messages(
        &self,
        owner: i64,
        conversation: uuid::Uuid,
        cursor: Option<String>,
        limit: usize,
    ) -> blinko_core::AppResult<blinko_core::domain::conversations::MessagePage> {
        SqliteAgentRepository::messages(self, owner, conversation, cursor, limit).await
    }
    async fn directory(
        &self,
        owner: i64,
    ) -> blinko_core::AppResult<Vec<blinko_core::domain::agent::AgentToolDefinition>> {
        SqliteAgentRepository::directory(self, owner).await
    }
    async fn insight_status(
        &self,
        owner: i64,
        run_id: uuid::Uuid,
    ) -> blinko_core::AppResult<String> {
        SqliteAgentRepository::insight_status(self, owner, run_id).await
    }
    async fn input(
        &self,
        owner: i64,
        id: uuid::Uuid,
    ) -> blinko_core::AppResult<blinko_core::domain::agent_execution::CreateAgentRunInput> {
        SqliteAgentRepository::input(self, owner, id).await
    }
    async fn remaining_ms(&self, owner: i64, run_id: uuid::Uuid) -> blinko_core::AppResult<u64> {
        SqliteAgentRepository::remaining_ms(self, owner, run_id).await
    }
    async fn approval_remaining_ms(
        &self,
        owner: i64,
        step_id: uuid::Uuid,
    ) -> blinko_core::AppResult<u64> {
        SqliteAgentRepository::approval_remaining_ms(self, owner, step_id).await
    }
    async fn inherit_insight_sources(
        &self,
        owner: i64,
        run_id: uuid::Uuid,
        previous: uuid::Uuid,
    ) -> blinko_core::AppResult<bool> {
        SqliteAgentRepository::inherit_insight_sources(self, owner, run_id, previous).await
    }
    async fn fail_approved_local(
        &self,
        lease: &blinko_core::domain::conversations::RunLease,
        step_id: uuid::Uuid,
        outcome: blinko_core::domain::agent_execution::AgentToolOutcome,
    ) -> blinko_core::AppResult<blinko_core::domain::agent_execution::AgentStep> {
        SqliteAgentRepository::fail_approved_local(self, lease, step_id, outcome).await
    }
    async fn history(
        &self,
        owner: i64,
        run_id: uuid::Uuid,
        max_bytes: usize,
    ) -> blinko_core::AppResult<(
        Vec<blinko_core::application::agent::context::AgentHistoryTurn>,
        bool,
    )> {
        SqliteAgentRepository::history(self, owner, run_id, max_bytes).await
    }
    fn conversations(
        &self,
    ) -> std::sync::Arc<dyn blinko_core::ports::conversations::ConversationRepository> {
        std::sync::Arc::new(self.conversations.clone())
    }

    async fn create_run(
        &self,
        owner: i64,
        conversation_id: Uuid,
        input: CreateAgentRunInput,
    ) -> AppResult<AgentRunDetails> {
        SqliteAgentRepository::create_run(self, owner, conversation_id, input).await
    }
    async fn get_run(&self, owner: i64, id: Uuid) -> AppResult<AgentRunDetails> {
        SqliteAgentRepository::get_run(self, owner, id).await
    }
    async fn steps(&self, owner: i64, run_id: Uuid) -> AppResult<Vec<AgentStep>> {
        SqliteAgentRepository::steps(self, owner, run_id).await
    }
    async fn begin_model_round(&self, lease: &RunLease) -> AppResult<u8> {
        SqliteAgentRepository::begin_model_round(self, lease).await
    }
    async fn record_round(
        &self,
        lease: &RunLease,
        index: u8,
        response: AgentRound,
        calls: Vec<PreparedAgentCall>,
    ) -> AppResult<Vec<AgentStep>> {
        SqliteAgentRepository::record_round(self, lease, index, response, calls).await
    }
    async fn decide(
        &self,
        owner: i64,
        step_id: Uuid,
        version: i64,
        decision: AgentDecision,
    ) -> AppResult<AgentStep> {
        SqliteAgentRepository::decide(self, owner, step_id, version, decision).await
    }
    async fn reserve_step(
        &self,
        lease: &RunLease,
        step_id: Uuid,
        version: i64,
    ) -> AppResult<AgentStep> {
        SqliteAgentRepository::reserve_step(self, lease, step_id, version).await
    }
    async fn finish_step(
        &self,
        lease: &RunLease,
        step_id: Uuid,
        outcome: AgentToolOutcome,
    ) -> AppResult<AgentStep> {
        SqliteAgentRepository::finish_step(self, lease, step_id, outcome).await
    }
    async fn set_phase(&self, lease: &RunLease, phase: AgentPhase) -> AppResult<()> {
        SqliteAgentRepository::set_phase(self, lease, phase).await
    }
}

pub(crate) async fn reserve_step_on(
    tx: &mut Transaction<'_, Sqlite>,
    lease: &RunLease,
    id: Uuid,
    version: i64,
) -> AppResult<AgentStep> {
    lock(tx, lease).await?;
    let step = step_on(tx, lease.run_id, id).await?;
    if step.version != version
        || !(step.state == AgentStepState::Approved
            || (step.state == AgentStepState::Proposed && step.effect == ToolEffect::Read))
    {
        return Err(conflict());
    }
    let value:Option<sqlx::types::Json<serde_json::Value>>=sqlx::query_scalar(&format!("UPDATE ai_agent_steps SET state='executing',version=version+1 WHERE id=?1 AND (effect='read' OR approval_expires_at>CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)) RETURNING {}", super::repository::STEP_JSON)).bind(id.to_string()).fetch_optional(&mut **tx).await.map_err(db)?;
    let step = decode(value.ok_or_else(conflict)?)?;
    sqlx::query("UPDATE ai_agent_runs SET phase='tool' WHERE run_id=?1")
        .bind(lease.run_id.to_string())
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    Ok(step)
}

impl SqliteAgentRepository {
    /// A failed local write transaction can be finalized only while still approved.
    /// A lost commit acknowledgement returns the already-committed success instead.
    pub async fn fail_approved_local(
        &self,
        lease: &RunLease,
        id: Uuid,
        outcome: AgentToolOutcome,
    ) -> AppResult<AgentStep> {
        let mut tx = begin_bounded(&self.pool).await?;
        lock(&mut tx, lease).await?;
        let step = step_on(&mut tx, lease.run_id, id).await?;
        if step.source != blinko_core::domain::agent::ToolSource::Builtin
            || step.effect != ToolEffect::ConfirmLocalWrite
        {
            return Err(conflict());
        }
        if step.state == AgentStepState::Succeeded {
            tx.commit().await.map_err(db)?;
            return Ok(step);
        }
        if step.state != AgentStepState::Approved
            || !outcome.is_error
            || outcome.certainty != OutcomeCertainty::Known
        {
            return Err(conflict());
        }
        let step = finish_step_on(&mut tx, &step, &outcome).await?;
        tx.commit().await.map_err(db)?;
        Ok(step)
    }
}
