//! Shared AI-2 estimator applied to tool definitions and complete Agent groups.
use crate::{
    AppError, AppResult,
    application::ai_budget::{effective_output, estimate, input_limit},
    domain::{
        agent::{AgentMessage, AgentRequest, AgentToolDefinition},
        ai_catalog::ModelSelection,
        conversations::GenerationParameters,
    },
};
#[derive(Clone)]
pub struct AgentHistoryTurn {
    pub source_run_id: Option<uuid::Uuid>,
    pub messages: Vec<AgentMessage>,
    pub complete: bool,
}
pub struct PreparedAgentRequest {
    pub retained_history_indices: Vec<usize>,
    pub request: AgentRequest,
    pub trimmed: bool,
}
fn message_cost(message: &AgentMessage) -> u64 {
    match message {
        AgentMessage::System(text) | AgentMessage::User(text) => estimate(text),
        AgentMessage::Assistant {
            content,
            reasoning,
            calls,
        } => estimate(content)
            .saturating_add(estimate(reasoning))
            .saturating_add(estimate(&serde_json::to_string(calls).unwrap_or_default())),
        AgentMessage::ToolResult {
            call_id, content, ..
        } => estimate(call_id).saturating_add(estimate(content)),
    }
}
pub fn prepare_agent_request(
    selection: &ModelSelection,
    history: &[AgentHistoryTurn],
    current: &[AgentMessage],
    tools: &[AgentToolDefinition],
    parameters: &GenerationParameters,
) -> AppResult<PreparedAgentRequest> {
    let invalid = || AppError::InvalidInput("Agent context exceeds selected model budget".into());
    let output = effective_output(&selection.budget, parameters.max_output_tokens)?;
    if current.is_empty()
        || tools.is_empty()
        || tools.len() > 16
        || selection.model.trim().is_empty()
        || parameters
            .temperature
            .is_some_and(|x| !x.is_finite() || !(0.0..=2.0).contains(&x))
    {
        return Err(invalid());
    }
    let mut cost = current
        .iter()
        .map(message_cost)
        .fold(0u64, u64::saturating_add);
    cost = cost.saturating_add(estimate(
        &serde_json::to_string(tools).map_err(|_| invalid())?,
    ));
    let limit = input_limit(&selection.budget, output);
    if cost > limit {
        return Err(invalid());
    }
    let mut retained = Vec::new();
    let mut trimmed = false;
    for (index, turn) in history.iter().enumerate().rev() {
        if !turn.complete {
            trimmed = true;
            continue;
        }
        let added = turn
            .messages
            .iter()
            .map(message_cost)
            .fold(0u64, u64::saturating_add);
        if cost.saturating_add(added) > limit {
            trimmed = true;
            break;
        }
        cost += added;
        retained.push((index, turn));
    }
    let mut messages = Vec::new();
    let retained_history_indices = retained.iter().rev().map(|(index, _)| *index).collect();
    for (_, turn) in retained.into_iter().rev() {
        messages.extend(turn.messages.clone());
    }
    messages.extend_from_slice(current);
    Ok(PreparedAgentRequest {
        retained_history_indices,
        request: AgentRequest {
            model: selection.model.clone(),
            messages,
            tools: tools.to_vec(),
            temperature: parameters.temperature,
            max_output_tokens: output,
        },
        trimmed,
    })
}
