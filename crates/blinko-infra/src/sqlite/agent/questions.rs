//! Commit one answer and its tool result atomically; retries never re-execute it.
use super::{
    SqliteAgentRepository,
    journal::{append_result_on, step_on},
};
use crate::sqlite::conversations::{
    repository::{conflict, db, missing},
    runs::{begin_bounded, live_on, lock_identity},
};
use blinko_core::{
    AppResult,
    domain::{
        agent::ToolEffect,
        agent_execution::{AgentStep, AgentStepState, AgentToolOutcome, OutcomeCertainty},
        insights::AgentAnswerInput,
    },
};
use uuid::Uuid;
impl SqliteAgentRepository {
    pub async fn answer_question(
        &self,
        owner: i64,
        step_id: Uuid,
        input: AgentAnswerInput,
    ) -> AppResult<AgentStep> {
        input.validate()?;
        let mut tx = begin_bounded(&self.pool).await?;
        let run:Option<String>=sqlx::query_scalar("SELECT s.run_id FROM ai_agent_steps s JOIN ai_runs r ON r.id=s.run_id WHERE s.id=?1 AND r.account_id=?2").bind(step_id.to_string()).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        let run = Uuid::parse_str(&run.ok_or_else(missing)?).map_err(db)?;
        lock_identity(&mut tx, run).await?;
        let step = step_on(&mut tx, run, step_id).await?;
        if step.effect != ToolEffect::AskUser || step.name != "interaction.ask_user" {
            return Err(conflict());
        }
        let receipt:Option<(String,i64,String)>=sqlx::query_as("SELECT request_id,expected_version,answer FROM ai_agent_answers WHERE step_id=?1 AND responder_id=?2").bind(step_id.to_string()).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        if let Some((request, version, answer)) = receipt {
            if request != input.request_id.to_string()
                || version != input.expected_version
                || answer != input.answer
            {
                return Err(conflict());
            }
            tx.commit().await.map_err(db)?;
            return Ok(step);
        }
        if !live_on(&mut tx, run, None).await?
            || step.state != AgentStepState::AwaitingAnswer
            || step.version != input.expected_version
        {
            return Err(conflict());
        }
        let outcome = AgentToolOutcome {
            content: serde_json::json!({"answer":input.answer}).to_string(),
            is_error: false,
            certainty: OutcomeCertainty::Known,
            source_note_ids: vec![],
        };
        let value:Option<sqlx::types::Json<serde_json::Value>>=sqlx::query_scalar(&format!("UPDATE ai_agent_steps SET state='answered',version=version+1,result=?2 WHERE id=?1 AND approval_expires_at>CAST(unixepoch('subsec')*1000 AS INTEGER) RETURNING {}",super::repository::STEP_JSON)).bind(step_id.to_string()).bind(sqlx::types::Json(&outcome)).fetch_optional(&mut *tx).await.map_err(db)?;
        let updated: AgentStep =
            serde_json::from_value(value.ok_or_else(conflict)?.0).map_err(db)?;
        sqlx::query("INSERT INTO ai_agent_answers(step_id,request_id,expected_version,responder_id,answer) VALUES(?1,?2,?3,?4,?5)").bind(step_id.to_string()).bind(input.request_id.to_string()).bind(input.expected_version).bind(owner).bind(&input.answer).execute(&mut *tx).await.map_err(db)?;
        append_result_on(&mut tx, &updated, &outcome).await?;
        tx.commit().await.map_err(db)?;
        Ok(updated)
    }
}
