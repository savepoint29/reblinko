use blinko_core::{
    application::ai_budget::apply_request_budget,
    domain::ai_catalog::{AiFeature, ModelBudget, ModelSelection},
};
use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{Extension, State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::post,
};
use blinko_contract::{ai::*, api::ErrorResponse};
use blinko_core::{
    AppError, AppResult, RequestContext,
    application::{
        ai::AiService,
        ai_features::{WritingAction, writing_request},
    },
    domain::ai::{
        AiError, AiFinishReason, AiMessage, AiProtocol, AiProviderEvent, AiRequest, AiRole,
    },
    ports::ai::{AiProvider, AiProviderStream},
};
use blinko_infra::ai::OpenAiCompatibleProvider;
use futures_util::{StreamExt, stream};

#[derive(Clone)]
pub struct AiRuntime {
    service: Arc<AiService>,
    model: String,
    budget: ModelBudget,
    selection: Option<ModelSelection>,
}

impl AiRuntime {
    #[must_use]
    pub fn new(provider: Arc<dyn AiProvider>, model: impl Into<String>) -> Self {
        Self {
            service: Arc::new(AiService::new(provider)),
            model: model.into(),
            budget: ModelBudget::default(),
            selection: None,
        }
    }

    /// Startup configuration only; persistent config/test management is P6.4.
    pub fn from_env() -> AppResult<Option<Self>> {
        Self::from_values(|name, default| {
            std::env::var(name).unwrap_or_else(|_| default.to_owned())
        })
    }

    fn from_values(read: impl Fn(&str, &str) -> String) -> AppResult<Option<Self>> {
        let enabled = read("BLINKO_AI_ENABLED", "false")
            .parse::<bool>()
            .map_err(|_| AppError::Configuration("invalid BLINKO_AI_ENABLED".to_owned()))?;
        if !enabled {
            return Ok(None);
        }
        let configuration_error =
            || AppError::Configuration("invalid AI provider configuration".to_owned());
        let protocol = read("BLINKO_AI_PROTOCOL", "openai-compatible")
            .parse::<AiProtocol>()
            .map_err(|_| configuration_error())?;
        if protocol != AiProtocol::OpenAiCompatible {
            return Err(configuration_error());
        }
        let model = read("BLINKO_AI_MODEL", "");
        if model.trim().is_empty() {
            return Err(configuration_error());
        }
        let timeout_ms = read("BLINKO_AI_TIMEOUT_MS", "60000")
            .parse::<u64>()
            .map_err(|_| configuration_error())?;
        let provider = OpenAiCompatibleProvider::new(
            &read("BLINKO_AI_BASE_URL", "https://api.openai.com/v1"),
            &read("BLINKO_AI_API_KEY", ""),
            Duration::from_millis(timeout_ms),
        )
        .map_err(|_| configuration_error())?;
        Ok(Some(Self::new(Arc::new(provider), model)))
    }
}

/// State-bound router can be merged into the application or tested with request context.
pub fn router<S: Clone + Send + Sync + 'static>(runtime: Option<AiRuntime>) -> Router<S> {
    routes(AiState::Fixed(runtime.map(Box::new)))
}

#[derive(Clone)]
enum AiState {
    Fixed(Option<Box<AiRuntime>>),
    /// Resolve the provider from whichever catalog the deployment stores.
    ///
    /// Holding the engine handle rather than a pool is what lets a SQLite deployment
    /// reach its own catalog; the two reads below are the only engine-specific parts.
    Saved(crate::DatabaseHandle),
}

pub fn saved_router<S: Clone + Send + Sync + 'static>(
    database: crate::DatabaseHandle,
) -> Router<S> {
    routes(AiState::Saved(database))
}

impl AiState {
    async fn resolve(
        self,
        context: &RequestContext,
        feature: AiFeature,
    ) -> Result<Option<AiRuntime>, (StatusCode, &'static str)> {
        if context.actor.is_none() {
            return Err((StatusCode::UNAUTHORIZED, "authentication required"));
        }
        match self {
            Self::Fixed(runtime) => Ok(runtime.map(|runtime| *runtime)),
            Self::Saved(database) => {
                let unavailable = || {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "AI configuration unavailable",
                    )
                };
                let saved = database
                    .load_catalog_optional()
                    .await
                    .map_err(|_| unavailable())?;
                let (config, selection, budget) = if let Some(saved) = saved {
                    if !saved.definition.enabled {
                        return Ok(None);
                    }
                    let resolved = blinko_infra::ai::catalog::resolve(&saved, feature, None)
                        .map_err(|_| unavailable())?;
                    let budget = resolved.selection.budget;
                    (resolved.provider, Some(resolved.selection), budget)
                } else {
                    (
                        database
                            .load_provider_config()
                            .await
                            .map_err(|_| unavailable())?,
                        None,
                        ModelBudget::default(),
                    )
                };
                if !config.enabled {
                    return Ok(None);
                }
                let provider = config.provider().map_err(|_| unavailable())?;
                Ok(Some(AiRuntime {
                    service: Arc::new(AiService::new(Arc::new(provider))),
                    model: config.model,
                    budget,
                    selection,
                }))
            }
        }
    }
}

fn routes<S: Clone + Send + Sync + 'static>(runtime: AiState) -> Router<S> {
    Router::new()
        .route("/api/v2/ai/chat/stream", post(chat_stream))
        .route("/api/v2/ai/write/stream", post(write_stream))
        .route("/api/v2/ai/summarize", post(summarize))
        .with_state(runtime)
}

async fn chat_stream(
    State(runtime): State<AiState>,
    Extension(context): Extension<RequestContext>,
    input: Result<Json<AiChatStreamRequest>, JsonRejection>,
) -> Response {
    let runtime = match runtime.resolve(&context, AiFeature::Chat).await {
        Ok(value) => value,
        Err((status, message)) => return api_error(status, message),
    };
    if context.actor.is_none() {
        return api_error(StatusCode::UNAUTHORIZED, "authentication required");
    }
    let Some(runtime) = runtime else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "AI is not configured");
    };
    let Ok(Json(input)) = input else {
        return api_error(StatusCode::BAD_REQUEST, "invalid AI chat request");
    };
    let messages = input
        .messages
        .into_iter()
        .map(|message| {
            AiMessage::text(
                match message.role {
                    AiChatRole::System => AiRole::System,
                    AiChatRole::User => AiRole::User,
                    AiChatRole::Assistant => AiRole::Assistant,
                },
                message.content,
            )
        })
        .collect();
    let mut request = AiRequest::new(runtime.model, messages);
    request.request_id = Some(context.request_id);
    request.temperature = input.temperature;
    request.max_output_tokens = input.max_output_tokens;
    if request.validate().is_err() || request.temperature.is_some_and(|value| value > 2.0) {
        return api_error(StatusCode::BAD_REQUEST, "invalid AI chat request");
    }
    if apply_request_budget(&mut request, &runtime.budget).is_err() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "AI input exceeds selected model context or output budget",
        );
    }
    streaming_response(
        runtime.service,
        request,
        context.request_id.to_string(),
        runtime.selection,
    )
}

async fn write_stream(
    State(runtime): State<AiState>,
    Extension(context): Extension<RequestContext>,
    input: Result<Json<AiWriteStreamRequest>, JsonRejection>,
) -> Response {
    let runtime = match runtime.resolve(&context, AiFeature::Writing).await {
        Ok(value) => value,
        Err((status, message)) => return api_error(status, message),
    };
    let runtime = match authorized_runtime(runtime, &context) {
        Ok(value) => value,
        Err((status, message)) => return api_error(status, message),
    };
    let Ok(Json(input)) = input else {
        return api_error(StatusCode::BAD_REQUEST, "invalid AI writing request");
    };
    if input.text.trim().is_empty()
        || input.target_language.as_ref().is_some_and(|value| {
            value.trim().is_empty() || value.len() > 100 || value.chars().any(char::is_control)
        })
    {
        return api_error(StatusCode::BAD_REQUEST, "invalid AI writing request");
    }
    let action = match input.action {
        AiWritingAction::Rewrite => WritingAction::Rewrite,
        AiWritingAction::Continue => WritingAction::Continue,
        AiWritingAction::Shorten => WritingAction::Shorten,
        AiWritingAction::Expand => WritingAction::Expand,
        AiWritingAction::Summarize => WritingAction::Summarize,
        AiWritingAction::Translate => WritingAction::Translate,
    };
    if action != WritingAction::Translate && input.target_language.is_some() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "target language is only valid for translation",
        );
    }
    let mut request = writing_request(
        runtime.model,
        action,
        input.text,
        input.target_language.as_deref(),
    );
    request.request_id = Some(context.request_id);
    request.temperature = input.temperature;
    request.max_output_tokens = input.max_output_tokens;
    if request.validate().is_err() || request.temperature.is_some_and(|value| value > 2.0) {
        return api_error(StatusCode::BAD_REQUEST, "invalid AI writing request");
    }
    if apply_request_budget(&mut request, &runtime.budget).is_err() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "AI input exceeds selected model context or output budget",
        );
    }
    streaming_response(
        runtime.service,
        request,
        context.request_id.to_string(),
        runtime.selection,
    )
}

async fn summarize(
    State(runtime): State<AiState>,
    Extension(context): Extension<RequestContext>,
    input: Result<Json<AiSummarizeRequest>, JsonRejection>,
) -> Response {
    let runtime = match runtime.resolve(&context, AiFeature::Writing).await {
        Ok(value) => value,
        Err((status, message)) => return api_error(status, message),
    };
    let runtime = match authorized_runtime(runtime, &context) {
        Ok(value) => value,
        Err((status, message)) => return api_error(status, message),
    };
    let Ok(Json(input)) = input else {
        return api_error(StatusCode::BAD_REQUEST, "invalid AI summary request");
    };
    let mut request = writing_request(runtime.model, WritingAction::Summarize, input.text, None);
    request.request_id = Some(context.request_id);
    request.max_output_tokens = input.max_output_tokens;
    if request.validate().is_err() {
        return api_error(StatusCode::BAD_REQUEST, "invalid AI summary request");
    }
    if apply_request_budget(&mut request, &runtime.budget).is_err() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "AI input exceeds selected model context or output budget",
        );
    }
    match runtime.service.complete(request).await {
        Ok(result) => Json(AiSummaryResponse {
            selection: runtime.selection.as_ref().map(crate::ai_catalog::selection),
            text: result.text,
            usage: result.usage.map(|value| AiUsageEvent {
                input_tokens: value.input_tokens,
                output_tokens: value.output_tokens,
                total_tokens: value.total_tokens,
            }),
            finish_reason: finish_reason(result.finish_reason),
        })
        .into_response(),
        Err(error) => {
            let status = match error {
                AiError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
                AiError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_GATEWAY,
            };
            let mut response = api_error(status, &error.to_string());
            if let AiError::RateLimited {
                retry_after: Some(value),
            } = error
                && let Ok(header) = value.as_secs().to_string().parse()
            {
                response.headers_mut().insert(header::RETRY_AFTER, header);
            }
            response
        }
    }
}

fn authorized_runtime(
    runtime: Option<AiRuntime>,
    context: &RequestContext,
) -> Result<AiRuntime, (StatusCode, &'static str)> {
    if context.actor.is_none() {
        return Err((StatusCode::UNAUTHORIZED, "authentication required"));
    }
    runtime.ok_or((StatusCode::SERVICE_UNAVAILABLE, "AI is not configured"))
}

fn finish_reason(reason: AiFinishReason) -> &'static str {
    match reason {
        AiFinishReason::Stop => "stop",
        AiFinishReason::Length => "length",
        AiFinishReason::ContentFiltered => "content_filter",
        _ => "other",
    }
}

fn streaming_response(
    service: Arc<AiService>,
    request: AiRequest,
    request_id: String,
    selection: Option<ModelSelection>,
) -> Response {
    let output = stream::unfold(
        Stage::Start(service, request, request_id, selection),
        |stage| async move {
            let result = match stage {
                Stage::Start(service, request, request_id, selection) => (
                    event(
                        "start",
                        AiStartEvent {
                            request_id,
                            selection: selection.as_ref().map(crate::ai_catalog::selection),
                        },
                    ),
                    Stage::Opening(service, request),
                ),
                Stage::Opening(service, request) => match service.stream(request).await {
                    Ok(mut source) => match source.next().await {
                        Some(item) => normalized(item, source),
                        None => (error_event(AiError::MalformedStream), Stage::End),
                    },
                    Err(error) => (error_event(error), Stage::End),
                },
                Stage::Streaming(mut source) => match source.next().await {
                    Some(item) => normalized(item, source),
                    None => (error_event(AiError::MalformedStream), Stage::End),
                },
                Stage::End => return None,
            };
            Some((Ok::<_, Infallible>(result.0), result.1))
        },
    );
    let mut response = Sse::new(output)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-cache, no-transform".parse().unwrap(),
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    response
}

enum Stage {
    Start(Arc<AiService>, AiRequest, String, Option<ModelSelection>),
    Opening(Arc<AiService>, AiRequest),
    Streaming(AiProviderStream),
    End,
}

fn normalized(item: Result<AiProviderEvent, AiError>, source: AiProviderStream) -> (Event, Stage) {
    let value = match item {
        Ok(AiProviderEvent::TextDelta { text }) => event("delta", AiTextEvent { text }),
        Ok(AiProviderEvent::ReasoningDelta { text }) => event("reasoning", AiTextEvent { text }),
        Ok(AiProviderEvent::Usage(usage)) => event(
            "usage",
            AiUsageEvent {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                total_tokens: usage.total_tokens,
            },
        ),
        Ok(AiProviderEvent::Done { finish_reason }) => {
            return (
                event(
                    "done",
                    AiDoneEvent {
                        finish_reason: self::finish_reason(finish_reason),
                    },
                ),
                Stage::End,
            );
        }
        Ok(_) => return (error_event(AiError::MalformedStream), Stage::End),
        Err(error) => return (error_event(error), Stage::End),
    };
    (value, Stage::Streaming(source))
}

pub(crate) fn error_event(error: AiError) -> Event {
    let (code, retry_after_ms) = match &error {
        AiError::OutputLimitExceeded => ("output_limit_exceeded", None),
        AiError::InvalidRequest(_) => ("invalid_request", None),
        AiError::InvalidConfiguration => ("invalid_configuration", None),
        AiError::ProviderRejected => ("provider_rejected", None),
        AiError::UnsupportedProtocol(_) => ("unsupported_protocol", None),
        AiError::UnsupportedContent => ("unsupported_content", None),
        AiError::Unauthorized => ("provider_unauthorized", None),
        AiError::Forbidden => ("provider_forbidden", None),
        AiError::RateLimited { retry_after } => (
            "rate_limited",
            retry_after.map(|value| u64::try_from(value.as_millis()).unwrap_or(u64::MAX)),
        ),
        AiError::Timeout => ("timeout", None),
        AiError::Cancelled => ("cancelled", None),
        AiError::Transport => ("transport", None),
        AiError::ProviderUnavailable => ("provider_unavailable", None),
        _ => ("malformed_stream", None),
    };
    event(
        "error",
        AiErrorEvent {
            code,
            message: error.to_string(),
            retry_after_ms,
        },
    )
}

fn event(name: &str, payload: impl serde::Serialize) -> Event {
    Event::default()
        .event(name)
        .json_data(payload)
        .expect("normalized SSE payload is serializable")
}

fn api_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(ErrorResponse {
            error: message.to_owned(),
        }),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn configured(changes: &[(&str, &str)]) -> AppResult<Option<AiRuntime>> {
        AiRuntime::from_values(|name, default| {
            changes
                .iter()
                .find(|(key, _)| *key == name)
                .map_or(default, |(_, value)| *value)
                .to_owned()
        })
    }
    #[test]
    fn disabled_configuration_does_not_require_credentials_or_model() {
        assert!(configured(&[]).unwrap().is_none());
    }
    #[test]
    fn enabled_configuration_requires_supported_protocol_model_and_bounded_timeout() {
        for changes in [
            vec![("BLINKO_AI_ENABLED", "true")],
            vec![
                ("BLINKO_AI_ENABLED", "true"),
                ("BLINKO_AI_MODEL", "model"),
                ("BLINKO_AI_PROTOCOL", "openai-responses"),
            ],
            vec![
                ("BLINKO_AI_ENABLED", "true"),
                ("BLINKO_AI_MODEL", "model"),
                ("BLINKO_AI_TIMEOUT_MS", "0"),
            ],
            vec![
                ("BLINKO_AI_ENABLED", "true"),
                ("BLINKO_AI_MODEL", "model"),
                ("BLINKO_AI_BASE_URL", "https://private-secret@host/v1"),
            ],
        ] {
            let error = configured(&changes).err().unwrap().to_string();
            assert!(!error.contains("private-secret"));
        }
        assert!(
            configured(&[
                ("BLINKO_AI_ENABLED", "true"),
                ("BLINKO_AI_MODEL", "local-model"),
                ("BLINKO_AI_BASE_URL", "http://127.0.0.1:11434/v1")
            ])
            .unwrap()
            .is_some()
        );
    }
}
