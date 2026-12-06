//! Bounded fragmented-call collection. No callable output exists before RoundEnd.
use crate::domain::{
    agent::{AgentProviderEvent, AgentRound, AgentToolCall},
    ai::{AiError, AiResult},
};
use std::collections::BTreeMap;
#[derive(Default)]
struct Fragments {
    id: String,
    name: String,
    arguments: String,
}
#[derive(Default)]
pub struct AgentRoundAssembler {
    content: String,
    reasoning: String,
    calls: BTreeMap<usize, Fragments>,
    usage: crate::domain::ai::AiUsage,
    ended: bool,
}
impl AgentRoundAssembler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push(&mut self, event: AgentProviderEvent) -> AiResult<Option<AgentRound>> {
        if self.ended {
            return Err(AiError::MalformedStream);
        }
        match event {
            AgentProviderEvent::TextDelta(text) => append(&mut self.content, &text, 1024 * 1024)?,
            AgentProviderEvent::ReasoningDelta(text) => {
                append(&mut self.reasoning, &text, 1024 * 1024)?
            }
            AgentProviderEvent::Usage(usage) => self.usage = usage,
            AgentProviderEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                if index >= 8 {
                    return Err(AiError::OutputLimitExceeded);
                }
                let call = self.calls.entry(index).or_default();
                append(&mut call.id, id.as_deref().unwrap_or(""), 128)?;
                append(&mut call.name, name.as_deref().unwrap_or(""), 128)?;
                append(&mut call.arguments, &arguments, 16 * 1024)?;
            }
            AgentProviderEvent::RoundEnd(finish_reason) => {
                self.ended = true;
                let mut calls = Vec::new();
                for (expected, (index, call)) in
                    std::mem::take(&mut self.calls).into_iter().enumerate()
                {
                    if expected != index || call.id.is_empty() || call.name.is_empty() {
                        return Err(AiError::MalformedStream);
                    }
                    let arguments: serde_json::Value = serde_json::from_str(&call.arguments)
                        .map_err(|_| AiError::MalformedStream)?;
                    if !arguments.is_object() {
                        return Err(AiError::MalformedStream);
                    }
                    calls.push(AgentToolCall {
                        id: call.id,
                        name: call.name,
                        arguments,
                    });
                }
                return Ok(Some(AgentRound {
                    content: std::mem::take(&mut self.content),
                    reasoning: std::mem::take(&mut self.reasoning),
                    calls,
                    usage: self.usage,
                    finish_reason,
                }));
            }
        }
        Ok(None)
    }
}
fn append(target: &mut String, fragment: &str, limit: usize) -> AiResult<()> {
    if target.len().saturating_add(fragment.len()) > limit {
        return Err(AiError::OutputLimitExceeded);
    }
    target.push_str(fragment);
    Ok(())
}
