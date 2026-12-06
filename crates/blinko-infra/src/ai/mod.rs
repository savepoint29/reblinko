//! OpenAI-compatible HTTP streaming adapter. Raw transport data never leaves this module.

pub mod catalog;
pub mod config;
mod decoder;

use std::{collections::VecDeque, time::Duration};

use async_trait::async_trait;
use blinko_core::{
    domain::ai::{
        AiContentPart, AiError, AiFinishReason, AiProtocol, AiProviderEvent, AiRequest, AiResult,
        AiRole, AiUsage,
    },
    ports::ai::{AiProvider, AiProviderStream},
};
use futures_util::stream;
use reqwest::{
    Client, Response, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER},
};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{Instant, timeout_at};
use url::Url;

use decoder::SseDecoder;

pub struct OpenAiCompatibleProvider {
    pub(crate) client: Client,
    pub(crate) endpoint: Url,
    timeout: Duration,
}

impl std::fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiCompatibleProvider")
            .field("protocol", &"openai-compatible")
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatibleProvider {
    /// base_url is an API root (e.g. /v1); credentials remain in sensitive client headers.
    pub fn new(base_url: &str, api_key: &str, timeout: Duration) -> AiResult<Self> {
        let mut endpoint = Url::parse(base_url).map_err(|_| AiError::InvalidConfiguration)?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || timeout.is_zero()
            || timeout > Duration::from_secs(3600)
        {
            return Err(AiError::InvalidConfiguration);
        }
        endpoint
            .path_segments_mut()
            .map_err(|_| AiError::InvalidConfiguration)?
            .pop_if_empty()
            .push("chat")
            .push("completions");
        let mut headers = HeaderMap::new();
        if !api_key.is_empty() {
            let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
                .map_err(|_| AiError::InvalidConfiguration)?;
            authorization.set_sensitive(true);
            headers.insert(AUTHORIZATION, authorization);
        }
        let mut builder = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout);
        if endpoint.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }) {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|_| AiError::InvalidConfiguration)?;
        Ok(Self {
            client,
            endpoint,
            timeout,
        })
    }
}

#[async_trait]
impl AiProvider for OpenAiCompatibleProvider {
    fn protocol(&self) -> AiProtocol {
        AiProtocol::OpenAiCompatible
    }

    async fn stream(&self, input: AiRequest) -> AiResult<AiProviderStream> {
        input.validate()?;
        if input.temperature.is_some_and(|value| value > 2.0) {
            return Err(AiError::ProviderRejected);
        }
        let mut messages = Vec::with_capacity(input.messages.len());
        for message in &input.messages {
            let role = match message.role {
                AiRole::System => "system",
                AiRole::User => "user",
                AiRole::Assistant => "assistant",
                _ => return Err(AiError::UnsupportedContent),
            };
            let mut content = String::new();
            for part in &message.content {
                match part {
                    AiContentPart::Text { text } => content.push_str(text),
                    _ => return Err(AiError::UnsupportedContent),
                }
            }
            messages.push(json!({"role": role, "content": content}));
        }
        let mut body = json!({"model": input.model, "messages": messages,
            "stream": true, "n": 1, "stream_options": {"include_usage": true}});
        if let Some(value) = input.temperature {
            body["temperature"] = json!(value);
        }
        if let Some(value) = input.max_output_tokens {
            body["max_tokens"] = json!(value);
        }
        let deadline = Instant::now() + self.timeout;
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(CONTENT_TYPE, "application/json")
            .header("accept", "text/event-stream")
            .body(serde_json::to_vec(&body).map_err(|_| AiError::ProviderRejected)?);
        if let Some(id) = input.request_id {
            request = request.header("x-request-id", id.to_string());
        }
        let response = timeout_at(deadline, request.send())
            .await
            .map_err(|_| AiError::Timeout)?
            .map_err(transport_error)?;
        if !response.status().is_success() {
            return Err(status_error(&response));
        }
        if !response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            })
        {
            return Err(AiError::MalformedStream);
        }
        let source = stream::unfold(
            ProviderState {
                response,
                decoder: SseDecoder::default(),
                events: VecDeque::new(),
                finish_reason: None,
                ended: false,
                deadline,
            },
            |mut state| async move {
                loop {
                    if Instant::now() >= state.deadline {
                        return Some((Err(AiError::Timeout), state));
                    }
                    if let Some(event) = state.events.pop_front() {
                        return Some((event, state));
                    }
                    if state.ended {
                        return None;
                    }
                    let chunk = match timeout_at(state.deadline, state.response.chunk()).await {
                        Err(_) => return Some((Err(AiError::Timeout), state)),
                        Ok(Err(error)) => return Some((Err(transport_error(error)), state)),
                        Ok(Ok(chunk)) => chunk,
                    };
                    let chunk = chunk?;
                    for data in state.decoder.feed(&chunk) {
                        if let Err(error) = data.and_then(|data| state.normalize(&data)) {
                            state.events.push_back(Err(error));
                            state.ended = true;
                        }
                        if state.ended {
                            break;
                        }
                    }
                }
            },
        );
        Ok(AiProviderStream::new(source))
    }
}

fn transport_error(error: reqwest::Error) -> AiError {
    if error.is_timeout() {
        AiError::Timeout
    } else {
        AiError::Transport
    }
}

fn status_error(response: &Response) -> AiError {
    match response.status() {
        StatusCode::UNAUTHORIZED => AiError::Unauthorized,
        StatusCode::FORBIDDEN => AiError::Forbidden,
        StatusCode::TOO_MANY_REQUESTS => AiError::RateLimited {
            retry_after: response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .map(Duration::from_secs),
        },
        status if status.is_server_error() => AiError::ProviderUnavailable,
        _ => AiError::ProviderRejected,
    }
}

struct ProviderState {
    response: Response,
    decoder: SseDecoder,
    events: VecDeque<AiResult<AiProviderEvent>>,
    finish_reason: Option<AiFinishReason>,
    ended: bool,
    deadline: Instant,
}

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: u32,
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Option<serde_json::Value>,
    function_call: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

impl ProviderState {
    fn normalize(&mut self, data: &str) -> AiResult<()> {
        if data.trim() == "[DONE]" {
            let finish_reason = self.finish_reason.ok_or(AiError::MalformedStream)?;
            self.events
                .push_back(Ok(AiProviderEvent::Done { finish_reason }));
            self.ended = true;
            return Ok(());
        }
        let chunk: Chunk = serde_json::from_str(data).map_err(|_| AiError::MalformedStream)?;
        if chunk.choices.len() > 1 {
            return Err(AiError::MalformedStream);
        }
        for choice in chunk.choices {
            if choice.index != 0 || self.finish_reason.is_some() {
                return Err(AiError::MalformedStream);
            }
            let delta = choice.delta.unwrap_or_default();
            if delta.tool_calls.is_some() || delta.function_call.is_some() {
                return Err(AiError::UnsupportedContent);
            }
            if let Some(text) = delta.reasoning_content.or(delta.reasoning)
                && !text.is_empty()
            {
                self.events
                    .push_back(Ok(AiProviderEvent::ReasoningDelta { text }));
            }
            if let Some(text) = delta.content
                && !text.is_empty()
            {
                self.events
                    .push_back(Ok(AiProviderEvent::TextDelta { text }));
            }
            if let Some(reason) = choice.finish_reason {
                self.finish_reason = Some(match reason.as_str() {
                    "stop" => AiFinishReason::Stop,
                    "length" => AiFinishReason::Length,
                    "content_filter" => AiFinishReason::ContentFiltered,
                    "tool_calls" | "function_call" => return Err(AiError::UnsupportedContent),
                    _ => AiFinishReason::Other,
                });
            }
        }
        if let Some(usage) = chunk.usage {
            let mut normalized = AiUsage::default();
            normalized.input_tokens = usage.prompt_tokens;
            normalized.output_tokens = usage.completion_tokens;
            normalized.total_tokens = usage.total_tokens;
            self.events
                .push_back(Ok(AiProviderEvent::Usage(normalized)));
        }
        Ok(())
    }
}

mod agent_stream;
