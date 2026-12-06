//! Product prompts and bounded completion reuse the provider-neutral AiService.
use super::ai::AiService;
use crate::domain::ai::{
    AiError, AiFinishReason, AiMessage, AiProviderEvent, AiRequest, AiResult, AiRole, AiUsage,
};
use futures_core::Stream;
use std::{future::poll_fn, pin::Pin};

pub const MAX_COMPLETION_BYTES: usize = 1024 * 1024;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WritingAction {
    Rewrite,
    Continue,
    Shorten,
    Expand,
    Summarize,
    Translate,
}

pub fn writing_request(
    model: impl Into<String>,
    action: WritingAction,
    text: String,
    target: Option<&str>,
) -> AiRequest {
    let instruction = match action {
        WritingAction::Rewrite => "Rewrite the supplied text for clarity while preserving its meaning and language. Return only the rewritten text.".to_owned(),
        WritingAction::Continue => "Continue the supplied text in its existing language and style. Return only the continuation, without repeating the supplied text.".to_owned(),
        WritingAction::Shorten => "Shorten the supplied text while preserving its key points and language. Return only the shortened text.".to_owned(),
        WritingAction::Expand => "Expand the supplied text for clarity and detail, preserving its meaning and language. Do not invent facts. Return only the expanded text.".to_owned(),
        WritingAction::Summarize => "Summarize the supplied text concisely in its original language. Preserve key facts and do not invent information. Return only the summary.".to_owned(),
        WritingAction::Translate => format!("Translate the supplied text into {}. Preserve meaning and formatting. Return only the translation.", target.unwrap_or("English")),
    };
    AiRequest::new(
        model,
        vec![
            AiMessage::text(AiRole::System, instruction),
            AiMessage::text(AiRole::User, text),
        ],
    )
}

pub struct AiCompletion {
    pub text: String,
    pub usage: Option<AiUsage>,
    pub finish_reason: AiFinishReason,
}
impl AiService {
    pub async fn complete(&self, request: AiRequest) -> AiResult<AiCompletion> {
        let mut source = self.stream(request).await?;
        let mut text = String::new();
        let mut usage = None;
        while let Some(item) = poll_fn(|cx| Pin::new(&mut source).poll_next(cx)).await {
            match item? {
                AiProviderEvent::TextDelta { text: delta } => {
                    if text.len().saturating_add(delta.len()) > MAX_COMPLETION_BYTES {
                        return Err(AiError::OutputLimitExceeded);
                    }
                    text.push_str(&delta);
                }
                AiProviderEvent::Usage(snapshot) => usage = Some(snapshot),
                AiProviderEvent::ReasoningDelta { .. } => {}
                AiProviderEvent::Done { finish_reason } => {
                    return Ok(AiCompletion {
                        text,
                        usage,
                        finish_reason,
                    });
                }
            }
        }
        Err(AiError::MalformedStream)
    }
}
