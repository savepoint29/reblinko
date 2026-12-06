use std::{
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use async_trait::async_trait;
use blinko_core::{
    domain::ai::{
        AiContentPart, AiError, AiFinishReason, AiMessage, AiProtocol, AiProviderEvent, AiRequest,
        AiRequestError, AiResult, AiRole, AiUsage,
    },
    ports::ai::{AiProvider, AiProviderStream},
};
use futures_core::{Stream, stream::FusedStream};
use futures_util::{FutureExt, StreamExt, stream};

fn request() -> AiRequest {
    AiRequest::new(
        "compatible-model",
        vec![AiMessage::text(AiRole::User, "你好")],
    )
}

fn next(stream: &mut AiProviderStream) -> Option<AiResult<AiProviderEvent>> {
    stream
        .next()
        .now_or_never()
        .expect("scripted source is ready")
}

fn done() -> AiProviderEvent {
    AiProviderEvent::Done {
        finish_reason: AiFinishReason::Stop,
    }
}

#[test]
fn stateless_history_and_ordered_text_parts_preserve_input() {
    let messages = vec![
        AiMessage::text(AiRole::System, " answer in Chinese "),
        AiMessage::new(
            AiRole::User,
            vec![
                AiContentPart::Text {
                    text: "第一部分\n".to_owned(),
                },
                AiContentPart::Text {
                    text: "第二部分".to_owned(),
                },
            ],
        ),
        AiMessage::text(AiRole::Assistant, "好的"),
        AiMessage::text(AiRole::User, "继续"),
    ];
    let mut input = AiRequest::new(" custom/model ", messages.clone());
    input.temperature = Some(0.0);
    input.max_output_tokens = Some(1);
    input.validate().expect("text history is valid");
    assert_eq!(input.messages, messages);
    assert_eq!(input.model, " custom/model ");
}

#[test]
fn invalid_request_reports_positions_without_echoing_input() {
    let cases = [
        (
            AiRequest::new(" \n", request().messages),
            AiRequestError::EmptyModel,
        ),
        (
            AiRequest::new("model", vec![]),
            AiRequestError::EmptyMessages,
        ),
        (
            AiRequest::new("model", vec![AiMessage::new(AiRole::User, vec![])]),
            AiRequestError::EmptyContent { message_index: 0 },
        ),
        (
            AiRequest::new(
                "private-model",
                vec![
                    AiMessage::text(AiRole::System, "private prompt"),
                    AiMessage::new(
                        AiRole::User,
                        vec![
                            AiContentPart::Text {
                                text: "private text".to_owned(),
                            },
                            AiContentPart::Text {
                                text: " \n\t".to_owned(),
                            },
                        ],
                    ),
                ],
            ),
            AiRequestError::EmptyText {
                message_index: 1,
                part_index: 1,
            },
        ),
    ];
    for (input, expected) in cases {
        let error = input.validate().expect_err("invalid input");
        assert_eq!(error, AiError::InvalidRequest(expected));
        assert!(!format!("{error} {error:?}").contains("private"));
    }
}

#[test]
fn request_rejects_nonfinite_temperature_and_zero_output_limit() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
        let mut input = request();
        input.temperature = Some(value);
        assert_eq!(
            input.validate(),
            Err(AiRequestError::InvalidTemperature.into())
        );
    }
    // Vendor-specific upper bounds belong to the adapter, not the shared core.
    let mut input = request();
    input.temperature = Some(3.0);
    assert!(input.validate().is_ok());
    input.max_output_tokens = Some(0);
    assert_eq!(
        input.validate(),
        Err(AiRequestError::ZeroMaxOutputTokens.into())
    );
}

#[test]
fn protocols_use_family_names_and_reserve_responses_without_vendor_aliases() {
    for (name, protocol) in [
        ("openai-compatible", AiProtocol::OpenAiCompatible),
        ("openai-responses", AiProtocol::OpenAiResponses),
    ] {
        assert_eq!(name.parse::<AiProtocol>().unwrap(), protocol);
        assert_eq!(protocol.to_string(), name);
    }
    for name in ["openai", "deepseek", "ollama", "private-provider-key"] {
        let error = name.parse::<AiProtocol>().unwrap_err();
        assert_eq!(error.to_string(), "unknown AI protocol");
        assert!(!format!("{error:?}").contains(name));
    }
}

struct MockProvider {
    events: Vec<AiResult<AiProviderEvent>>,
    observed: Arc<Mutex<Option<AiRequest>>>,
}

#[async_trait]
impl AiProvider for MockProvider {
    fn protocol(&self) -> AiProtocol {
        AiProtocol::OpenAiCompatible
    }

    async fn stream(&self, input: AiRequest) -> AiResult<AiProviderStream> {
        input.validate()?;
        *self.observed.lock().unwrap() = Some(input);
        Ok(AiProviderStream::new(stream::iter(self.events.clone())))
    }
}

#[test]
fn dyn_provider_preserves_reasoning_text_order_and_partial_usage_snapshots() {
    let mut usage = AiUsage::default();
    usage.input_tokens = Some(0);
    usage.output_tokens = Some(7);
    let events = vec![
        Ok(AiProviderEvent::ReasoningDelta {
            text: "思考".to_owned(),
        }),
        Ok(AiProviderEvent::TextDelta {
            text: "你".to_owned(),
        }),
        Ok(AiProviderEvent::ReasoningDelta {
            text: "继续".to_owned(),
        }),
        Ok(AiProviderEvent::TextDelta {
            text: "好".to_owned(),
        }),
        Ok(AiProviderEvent::Usage(usage)),
        Ok(done()),
    ];
    let observed = Arc::new(Mutex::new(None));
    let provider: Arc<dyn AiProvider> = Arc::new(MockProvider {
        events: events.clone(),
        observed: Arc::clone(&observed),
    });
    assert_eq!(provider.protocol(), AiProtocol::OpenAiCompatible);
    let input = request();
    let output = provider
        .stream(input.clone())
        .now_or_never()
        .unwrap()
        .unwrap();
    assert_eq!(*observed.lock().unwrap(), Some(input));
    let actual = output.collect::<Vec<_>>().now_or_never().unwrap();
    assert_eq!(actual, events);
    let AiProviderEvent::Usage(actual_usage) = actual[4].as_ref().unwrap() else {
        panic!("usage")
    };
    assert_eq!(actual_usage.total_tokens, None);
    assert_eq!(actual_usage.input_tokens, Some(0));
}

#[test]
fn provider_setup_rejects_invalid_input_before_a_stream_is_returned() {
    let observed = Arc::new(Mutex::new(None));
    let provider: Box<dyn AiProvider> = Box::new(MockProvider {
        events: vec![Ok(done())],
        observed: Arc::clone(&observed),
    });
    let result = provider
        .stream(AiRequest::new("model", vec![]))
        .now_or_never()
        .unwrap();
    assert!(matches!(
        result,
        Err(AiError::InvalidRequest(AiRequestError::EmptyMessages))
    ));
    assert!(observed.lock().unwrap().is_none());
}

struct ProbeSource {
    item: Option<AiResult<AiProviderEvent>>,
    dropped: Arc<AtomicBool>,
    polls: Arc<AtomicUsize>,
    pending: bool,
}

struct SetupGuard(Arc<AtomicBool>);

impl Drop for SetupGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct PendingSetupProvider {
    dropped: Arc<AtomicBool>,
}

#[async_trait]
impl AiProvider for PendingSetupProvider {
    fn protocol(&self) -> AiProtocol {
        AiProtocol::OpenAiCompatible
    }

    async fn stream(&self, input: AiRequest) -> AiResult<AiProviderStream> {
        input.validate()?;
        let _guard = SetupGuard(Arc::clone(&self.dropped));
        futures_util::future::pending::<()>().await;
        unreachable!("scripted connection setup stays pending")
    }
}

#[test]
fn dropping_provider_setup_future_releases_its_owned_work() {
    let dropped = Arc::new(AtomicBool::new(false));
    let provider: Box<dyn AiProvider> = Box::new(PendingSetupProvider {
        dropped: Arc::clone(&dropped),
    });
    let mut future = provider.stream(request());
    assert!(future.as_mut().now_or_never().is_none());
    assert!(!dropped.load(Ordering::SeqCst));
    drop(future);
    assert!(dropped.load(Ordering::SeqCst));
}

impl Stream for ProbeSource {
    type Item = AiResult<AiProviderEvent>;
    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        if self.pending {
            Poll::Pending
        } else {
            Poll::Ready(self.item.take())
        }
    }
}

impl Drop for ProbeSource {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[test]
fn terminal_events_release_the_source_and_stop_polling_immediately() {
    for terminal in [Ok(done()), Err(AiError::Timeout), Err(AiError::Cancelled)] {
        let dropped = Arc::new(AtomicBool::new(false));
        let polls = Arc::new(AtomicUsize::new(0));
        let mut output = AiProviderStream::new(ProbeSource {
            item: Some(terminal.clone()),
            dropped: Arc::clone(&dropped),
            polls: Arc::clone(&polls),
            pending: false,
        });
        assert!(!output.is_terminated());
        assert_eq!(next(&mut output), Some(terminal));
        assert!(dropped.load(Ordering::SeqCst));
        assert!(output.is_terminated());
        assert_eq!(next(&mut output), None);
        assert_eq!(next(&mut output), None);
        assert_eq!(polls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn dropping_pending_stream_releases_owned_work_without_a_runtime_dependency() {
    let dropped = Arc::new(AtomicBool::new(false));
    let mut output = AiProviderStream::new(ProbeSource {
        item: None,
        dropped: Arc::clone(&dropped),
        polls: Arc::new(AtomicUsize::new(0)),
        pending: true,
    });
    assert!(output.next().now_or_never().is_none());
    assert!(!output.is_terminated());
    assert!(!dropped.load(Ordering::SeqCst));
    drop(output);
    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn unexpected_eof_is_a_single_malformed_stream_error() {
    for prefix in [
        vec![],
        vec![Ok(AiProviderEvent::TextDelta {
            text: "partial".to_owned(),
        })],
    ] {
        let mut expected = prefix.clone();
        expected.push(Err(AiError::MalformedStream));
        let mut output = AiProviderStream::new(stream::iter(prefix));
        let actual = output.by_ref().collect::<Vec<_>>().now_or_never().unwrap();
        assert_eq!(actual, expected);
        assert!(output.is_terminated());
        assert_eq!(next(&mut output), None);
    }
}

#[test]
fn data_after_done_is_never_exposed_and_errors_remain_typed_terminal_items() {
    let mut output = AiProviderStream::new(stream::iter(vec![
        Ok(done()),
        Ok(AiProviderEvent::TextDelta {
            text: "late".to_owned(),
        }),
        Ok(done()),
    ]));
    assert_eq!(next(&mut output), Some(Ok(done())));
    assert_eq!(next(&mut output), None);

    for error in [
        AiError::Unauthorized,
        AiError::Forbidden,
        AiError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
        },
        AiError::Transport,
        AiError::ProviderUnavailable,
        AiError::MalformedStream,
        AiError::UnsupportedProtocol(AiProtocol::OpenAiResponses),
        AiError::UnsupportedContent,
    ] {
        let mut output = AiProviderStream::new(stream::iter(vec![Err(error.clone()), Ok(done())]));
        assert_eq!(next(&mut output), Some(Err(error)));
        assert_eq!(next(&mut output), None);
    }
}
