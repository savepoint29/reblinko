//! Validate an entire round before reserving any tool effect.
use crate::{
    domain::agent::{AgentAction, AgentFinishReason, AgentRound, AgentToolDefinition},
    error::{AppError, AppResult},
};
use std::collections::BTreeSet;

#[derive(Default)]
pub struct AgentMachine {
    rounds: u8,
    calls: usize,
    questions: u8,
    text_bytes: usize,
    reasoning_bytes: usize,
    signatures: BTreeSet<String>,
    ids: BTreeSet<String>,
}
fn invalid() -> AppError {
    AppError::InvalidInput("Invalid or over-budget Agent round".into())
}
impl AgentMachine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn begin_round(&mut self) -> AppResult<()> {
        if self.rounds >= 6 {
            return Err(invalid());
        }
        self.rounds += 1;
        Ok(())
    }
    pub fn account_delta(&mut self, text_bytes: usize, reasoning_bytes: usize) -> AppResult<()> {
        let text = self
            .text_bytes
            .checked_add(text_bytes)
            .ok_or_else(invalid)?;
        let reasoning = self
            .reasoning_bytes
            .checked_add(reasoning_bytes)
            .ok_or_else(invalid)?;
        if text > 1024 * 1024 || reasoning > 1024 * 1024 {
            return Err(invalid());
        }
        self.text_bytes = text;
        self.reasoning_bytes = reasoning;
        Ok(())
    }
    pub fn accept_round(
        &mut self,
        round: AgentRound,
        tools: &[AgentToolDefinition],
    ) -> AppResult<AgentAction> {
        if self.rounds == 0 {
            return Err(invalid());
        }
        if round.finish_reason == AgentFinishReason::Stop && round.calls.is_empty() {
            return Ok(AgentAction::Finish(round));
        }
        if round.finish_reason != AgentFinishReason::ToolCalls
            || round.calls.is_empty()
            || self.rounds >= 6
            || round.calls.len() + self.calls > 8
        {
            return Err(invalid());
        }
        let questions = round
            .calls
            .iter()
            .filter(|call| {
                tools
                    .iter()
                    .any(|tool| tool.alias == call.name && tool.name == "interaction.ask_user")
            })
            .count();
        if questions > 0 && (round.calls.len() != 1 || self.questions >= 2) {
            return Err(invalid());
        }
        let mut ids = self.ids.clone();
        let mut signatures = self.signatures.clone();
        for call in &round.calls {
            let definition = tools
                .iter()
                .find(|tool| tool.alias == call.name)
                .ok_or_else(invalid)?;
            if call.id.is_empty()
                || call.id.len() > 128
                || !ids.insert(call.id.clone())
                || !call.arguments.is_object()
                || call.arguments.to_string().len() > 16 * 1024
            {
                return Err(invalid());
            }
            // serde_json uses sorted object maps, including nested objects.
            let signature = format!("{}:{}", call.name, call.arguments);
            if !signatures.insert(signature) {
                return Err(invalid());
            }
            if matches!(definition.source, crate::domain::agent::ToolSource::Builtin) {
                validate_builtin(&definition.name, &call.arguments)?;
            }
        }
        self.questions += questions as u8;
        self.ids = ids;
        self.signatures = signatures;
        self.calls += round.calls.len();
        Ok(AgentAction::Execute(round))
    }
}
pub(super) fn validate_builtin(name: &str, arguments: &serde_json::Value) -> AppResult<()> {
    if matches!(name, "notes.summarize_range" | "notes.stats") {
        let filter: crate::domain::insights::NoteRangeFilter =
            serde_json::from_value(arguments.clone()).map_err(|_| invalid())?;
        return filter.validate();
    }
    if name == "interaction.ask_user" {
        let question: crate::domain::insights::AgentQuestion =
            serde_json::from_value(arguments.clone()).map_err(|_| invalid())?;
        return question.validate();
    }
    let object = arguments.as_object().ok_or_else(invalid)?;
    let allowed: &[&str] = match name {
        "notes.search" => &["query", "limit"],
        "notes.get" => &["note_id", "offset", "limit"],
        "notes.create" => &["content"],
        "notes.update_content" => &["note_id", "content"],
        _ => return Err(invalid()),
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid());
    }
    if matches!(name, "notes.get" | "notes.update_content")
        && !object
            .get("note_id")
            .and_then(serde_json::Value::as_i64)
            .is_some_and(|id| id > 0)
    {
        return Err(invalid());
    }
    if name == "notes.search"
        && !object
            .get("query")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|query| !query.trim().is_empty())
    {
        return Err(invalid());
    }
    if matches!(name, "notes.create" | "notes.update_content")
        && !object
            .get("content")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|body| !body.trim().is_empty() && body.len() <= 12 * 1024)
    {
        return Err(invalid());
    }
    if let Some(offset) = object.get("offset") {
        offset.as_u64().ok_or_else(invalid)?;
    }
    if let Some(limit) = object.get("limit") {
        let maximum = if name == "notes.search" { 10 } else { 4000 };
        if !limit.as_u64().is_some_and(|n| n > 0 && n <= maximum) {
            return Err(invalid());
        }
    }
    Ok(())
}
