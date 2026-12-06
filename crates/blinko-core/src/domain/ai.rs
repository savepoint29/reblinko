//! Internal, provider-neutral AI contracts. HTTP DTOs and provider wire data live elsewhere.

use std::{str::FromStr, time::Duration};

use thiserror::Error;

pub type AiResult<T> = Result<T, AiError>;

/// Roles supported by text-only P6. Future tool roles can be added independently.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AiRole {
    System,
    User,
    Assistant,
}

/// Ordered content parts allow future multimodal/tool content without replacing messages.
#[non_exhaustive]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AiContentPart {
    Text { text: String },
}

#[non_exhaustive]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiMessage {
    pub role: AiRole,
    pub content: Vec<AiContentPart>,
}

impl AiMessage {
    #[must_use]
    pub fn new(role: AiRole, content: Vec<AiContentPart>) -> Self {
        Self { role, content }
    }

    #[must_use]
    pub fn text(role: AiRole, text: impl Into<String>) -> Self {
        Self::new(role, vec![AiContentPart::Text { text: text.into() }])
    }
}

/// A stateless generation request. Credentials, endpoints and provider JSON are excluded.
/// Non-exhaustive structs allow future typed continuation/tool fields without raw JSON bags.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub struct AiRequest {
    pub request_id: Option<uuid::Uuid>,
    pub model: String,
    pub messages: Vec<AiMessage>,
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u64>,
}

impl AiRequest {
    #[must_use]
    pub fn new(model: impl Into<String>, messages: Vec<AiMessage>) -> Self {
        Self {
            request_id: None,
            model: model.into(),
            messages,
            temperature: None,
            max_output_tokens: None,
        }
    }

    /// Checks shared invariants without rewriting model names or prompt content.
    /// Adapters must also enforce their protocol-specific parameter/capability limits.
    pub fn validate(&self) -> AiResult<()> {
        if self.model.trim().is_empty() {
            return Err(AiRequestError::EmptyModel.into());
        }
        if self.messages.is_empty() {
            return Err(AiRequestError::EmptyMessages.into());
        }
        for (message_index, message) in self.messages.iter().enumerate() {
            if message.content.is_empty() {
                return Err(AiRequestError::EmptyContent { message_index }.into());
            }
            for (part_index, part) in message.content.iter().enumerate() {
                match part {
                    AiContentPart::Text { text } if text.trim().is_empty() => {
                        return Err(AiRequestError::EmptyText {
                            message_index,
                            part_index,
                        }
                        .into());
                    }
                    AiContentPart::Text { .. } => {}
                }
            }
        }
        if self
            .temperature
            .is_some_and(|value| !value.is_finite() || value < 0.0)
        {
            return Err(AiRequestError::InvalidTemperature.into());
        }
        if self.max_output_tokens == Some(0) {
            return Err(AiRequestError::ZeroMaxOutputTokens.into());
        }
        Ok(())
    }
}

/// Protocol family, not vendor identity. Responses is reserved, not implemented in P6.1.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AiProtocol {
    OpenAiCompatible,
    OpenAiResponses,
}

impl AiProtocol {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
            Self::OpenAiResponses => "openai-responses",
        }
    }
}

impl std::fmt::Display for AiProtocol {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for AiProtocol {
    type Err = AiProtocolParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "openai-compatible" => Ok(Self::OpenAiCompatible),
            "openai-responses" => Ok(Self::OpenAiResponses),
            _ => Err(AiProtocolParseError),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[error("unknown AI protocol")]
pub struct AiProtocolParseError;

/// Provider-reported cumulative snapshot, never an increment. None means unknown, not zero.
/// Preserve an explicitly reported total; do not infer it from partial counts.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AiUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AiFinishReason {
    Stop,
    Length,
    ContentFiltered,
    /// A normalized fallback; raw vendor finish labels are not part of the core contract.
    Other,
}

/// Internal events; these are not the external start/delta/reasoning/usage/done SSE DTOs.
#[non_exhaustive]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AiProviderEvent {
    TextDelta { text: String },
    ReasoningDelta { text: String },
    Usage(AiUsage),
    Done { finish_reason: AiFinishReason },
}

/// Structured validation errors deliberately omit model/prompt values.
#[non_exhaustive]
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum AiRequestError {
    #[error("AI model must not be empty")]
    EmptyModel,
    #[error("AI request must contain messages")]
    EmptyMessages,
    #[error("AI message {message_index} must contain content")]
    EmptyContent { message_index: usize },
    #[error("AI message {message_index} text part {part_index} must not be empty")]
    EmptyText {
        message_index: usize,
        part_index: usize,
    },
    #[error("AI temperature must be finite and non-negative")]
    InvalidTemperature,
    #[error("AI output token limit must be positive")]
    ZeroMaxOutputTokens,
}

/// Safe classified failures. Adapters must not embed credentials, URLs or provider bodies.
#[non_exhaustive]
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum AiError {
    #[error("AI provider output exceeded the response limit")]
    OutputLimitExceeded,
    #[error("AI provider configuration is invalid")]
    InvalidConfiguration,
    #[error("AI provider rejected the request")]
    ProviderRejected,
    #[error(transparent)]
    InvalidRequest(#[from] AiRequestError),
    #[error("AI protocol {0} is not supported by this provider")]
    UnsupportedProtocol(AiProtocol),
    #[error("AI content is not supported by this provider")]
    UnsupportedContent,
    #[error("AI provider authentication failed")]
    Unauthorized,
    #[error("AI provider access was denied")]
    Forbidden,
    #[error("AI provider rate limit exceeded")]
    RateLimited { retry_after: Option<Duration> },
    #[error("AI provider request timed out")]
    Timeout,
    #[error("AI request was cancelled")]
    Cancelled,
    #[error("AI provider transport failed")]
    Transport,
    #[error("AI provider is unavailable")]
    ProviderUnavailable,
    #[error("AI provider returned an invalid or incomplete stream")]
    MalformedStream,
}
