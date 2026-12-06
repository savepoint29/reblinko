//! Local proposals capture their immutable before-image from the owned repository.
use super::tools::{builtin_tool_definitions, validate_builtin_arguments};
use crate::{
    ActorContext, AppError, AppResult,
    domain::{
        agent::{AgentToolCall, AgentToolDefinition, ToolEffect, ToolSource},
        agent_execution::{AgentStep, PreparedAgentCall},
        conversations::RunLease,
    },
    ports::agent::AgentNoteToolRepository,
};
use std::sync::Arc;
pub struct AgentNoteToolService {
    repository: Arc<dyn AgentNoteToolRepository>,
}
impl AgentNoteToolService {
    pub fn new(repository: Arc<dyn AgentNoteToolRepository>) -> Self {
        Self { repository }
    }
    pub async fn prepare(
        &self,
        actor: &ActorContext,
        definition: &AgentToolDefinition,
        call: &AgentToolCall,
    ) -> AppResult<PreparedAgentCall> {
        if definition.source != ToolSource::Builtin
            || definition.alias != call.name
            || !builtin_tool_definitions().contains(definition)
        {
            return Err(AppError::InvalidInput(
                "Invalid built-in tool binding".into(),
            ));
        }
        validate_builtin_arguments(&definition.name, &call.arguments)?;
        let target_snapshot = if definition.name == "notes.update_content" {
            let note_id = call.arguments["note_id"]
                .as_i64()
                .ok_or_else(|| AppError::InvalidInput("Invalid note ID".into()))?;
            Some(
                self.repository
                    .prepare_target(actor.account_id, note_id)
                    .await?,
            )
        } else {
            None
        };
        Ok(PreparedAgentCall {
            call: call.clone(),
            definition: definition.clone(),
            target_snapshot,
        })
    }
    pub async fn execute(
        &self,
        actor: &ActorContext,
        lease: &RunLease,
        step: &AgentStep,
    ) -> AppResult<AgentStep> {
        if step.run_id != lease.run_id
            || step.source != ToolSource::Builtin
            || step.effect != ToolEffect::ConfirmLocalWrite
        {
            return Err(AppError::InvalidInput("Invalid local write step".into()));
        }
        self.repository
            .execute_approved(actor.account_id, lease, step.id)
            .await
    }
}
