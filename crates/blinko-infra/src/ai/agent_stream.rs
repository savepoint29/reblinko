//! Owned OpenAI-compatible tool stream; ordinary text decoding stays separate.
use super::{OpenAiCompatibleProvider, decoder::SseDecoder, status_error, transport_error};
use async_trait::async_trait;
use blinko_core::{
    domain::{
        agent::{AgentFinishReason, AgentMessage, AgentProviderEvent, AgentRequest},
        ai::{AiError, AiResult, AiUsage},
    },
    ports::agent::{AgentProvider, AgentProviderStream},
};
use futures_util::stream;
use reqwest::{Response, header::CONTENT_TYPE};
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use tokio::time::{Instant, timeout_at};

#[async_trait]
impl AgentProvider for OpenAiCompatibleProvider {
    async fn stream(&self, input: AgentRequest) -> AiResult<AgentProviderStream> {
        if input.model.trim().is_empty()
            || input.messages.is_empty()
            || input.tools.is_empty()
            || input.tools.len() > 16
            || input.max_output_tokens == 0
            || input
                .temperature
                .is_some_and(|x| !x.is_finite() || !(0.0..=2.0).contains(&x))
        {
            return Err(AiError::ProviderRejected);
        }
        let mut aliases = std::collections::BTreeSet::new();
        for tool in &input.tools {
            if tool.alias.is_empty()
                || tool.alias.len() > 64
                || !tool
                    .alias
                    .bytes()
                    .all(|x| x.is_ascii_alphanumeric() || x == b'_' || x == b'-')
                || !aliases.insert(&tool.alias)
                || tool.description.len() > 4096
                || tool.input_schema.to_string().len() > 32768
                || !tool.input_schema.is_object()
            {
                return Err(AiError::ProviderRejected);
            }
        }
        let messages:Vec<_>=input.messages.iter().map(|message| match message {
            AgentMessage::System(content)=>json!({"role":"system","content":content}),
            AgentMessage::User(content)=>json!({"role":"user","content":content}),
            AgentMessage::Assistant{content,reasoning,calls}=> {
                let mut value=json!({"role":"assistant","content":content});
                if !reasoning.is_empty() { value["reasoning_content"]=json!(reasoning); }
                if !calls.is_empty() { value["tool_calls"]=json!(calls.iter().map(|c| json!({"id":c.id,"type":"function","function":{"name":c.name,"arguments":c.arguments.to_string()}})).collect::<Vec<_>>()); }
                value
            }
            AgentMessage::ToolResult{call_id,content,..}=>json!({"role":"tool","tool_call_id":call_id,"content":content}),
        }).collect();
        let tools:Vec<_>=input.tools.iter().map(|tool|json!({"type":"function","function":{"name":tool.alias,"description":tool.description,"parameters":tool.input_schema}})).collect();
        let mut body = json!({"model":input.model,"messages":messages,"tools":tools,"stream":true,"n":1,"stream_options":{"include_usage":true},"max_tokens":input.max_output_tokens});
        if let Some(temperature) = input.temperature {
            body["temperature"] = json!(temperature);
        }
        let deadline = Instant::now() + self.timeout;
        let response = timeout_at(
            deadline,
            self.client
                .post(self.endpoint.clone())
                .header(CONTENT_TYPE, "application/json")
                .header("accept", "text/event-stream")
                .json(&body)
                .send(),
        )
        .await
        .map_err(|_| AiError::Timeout)?
        .map_err(transport_error)?;
        if !response.status().is_success() {
            return Err(status_error(&response));
        }
        if !response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|x| x.to_str().ok())
            .is_some_and(|x| {
                x.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            })
        {
            return Err(AiError::MalformedStream);
        }
        let source = stream::unfold(
            State {
                response,
                decoder: SseDecoder::default(),
                events: VecDeque::new(),
                finish: None,
                ended: false,
                deadline,
                text_bytes: 0,
                reasoning_bytes: 0,
                argument_bytes: 0,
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
                        Ok(Ok(chunk)) => chunk?,
                    };
                    for frame in state.decoder.feed(&chunk) {
                        if let Err(error) = frame.and_then(|data| state.normalize(&data)) {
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
        Ok(AgentProviderStream::new(source))
    }
}
struct State {
    response: Response,
    decoder: SseDecoder,
    events: VecDeque<AiResult<AgentProviderEvent>>,
    finish: Option<AgentFinishReason>,
    ended: bool,
    deadline: Instant,
    text_bytes: usize,
    reasoning_bytes: usize,
    argument_bytes: usize,
}
#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}
#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: usize,
    delta: Option<Delta>,
    finish_reason: Option<String>,
}
#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Option<Vec<ToolDelta>>,
    function_call: Option<serde_json::Value>,
}
#[derive(Deserialize)]
struct ToolDelta {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<FunctionDelta>,
}
#[derive(Default, Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}
#[derive(Deserialize)]
struct Usage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
}
impl State {
    fn normalize(&mut self, data: &str) -> AiResult<()> {
        if data.trim() == "[DONE]" {
            self.events.push_back(Ok(AgentProviderEvent::RoundEnd(
                self.finish.ok_or(AiError::MalformedStream)?,
            )));
            self.ended = true;
            return Ok(());
        }
        let chunk: Chunk = serde_json::from_str(data).map_err(|_| AiError::MalformedStream)?;
        if chunk.choices.len() > 1 {
            return Err(AiError::MalformedStream);
        }
        for choice in chunk.choices {
            if choice.index != 0 || self.finish.is_some() {
                return Err(AiError::MalformedStream);
            }
            let delta = choice.delta.unwrap_or_default();
            if delta.function_call.is_some() {
                return Err(AiError::UnsupportedContent);
            }
            if let Some(text) = delta.reasoning_content.or(delta.reasoning) {
                self.reasoning_bytes = self.reasoning_bytes.saturating_add(text.len());
                if self.reasoning_bytes > 1024 * 1024 {
                    return Err(AiError::OutputLimitExceeded);
                }
                self.events
                    .push_back(Ok(AgentProviderEvent::ReasoningDelta(text)));
            }
            if let Some(text) = delta.content {
                self.text_bytes = self.text_bytes.saturating_add(text.len());
                if self.text_bytes > 1024 * 1024 {
                    return Err(AiError::OutputLimitExceeded);
                }
                self.events
                    .push_back(Ok(AgentProviderEvent::TextDelta(text)));
            }
            for call in delta.tool_calls.unwrap_or_default() {
                if call.index >= 8 || call.kind.as_deref().is_some_and(|x| x != "function") {
                    return Err(AiError::MalformedStream);
                }
                let function = call.function.unwrap_or_default();
                let arguments = function.arguments.unwrap_or_default();
                self.argument_bytes = self.argument_bytes.saturating_add(arguments.len());
                if self.argument_bytes > 8 * 16 * 1024
                    || call.id.as_ref().is_some_and(|x| x.len() > 128)
                    || function.name.as_ref().is_some_and(|x| x.len() > 128)
                {
                    return Err(AiError::OutputLimitExceeded);
                }
                self.events.push_back(Ok(AgentProviderEvent::ToolCallDelta {
                    index: call.index,
                    id: call.id,
                    name: function.name,
                    arguments,
                }));
            }
            if let Some(reason) = choice.finish_reason {
                self.finish = Some(match reason.as_str() {
                    "stop" => AgentFinishReason::Stop,
                    "tool_calls" => AgentFinishReason::ToolCalls,
                    "length" => AgentFinishReason::Length,
                    "content_filter" => AgentFinishReason::ContentFiltered,
                    _ => AgentFinishReason::Other,
                });
            }
        }
        if let Some(usage) = chunk.usage {
            let mut value = AiUsage::default();
            value.input_tokens = usage.prompt_tokens;
            value.output_tokens = usage.completion_tokens;
            value.total_tokens = usage.total_tokens;
            self.events.push_back(Ok(AgentProviderEvent::Usage(value)));
        }
        Ok(())
    }
}
