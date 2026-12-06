#[path = "../../../tests/support/ai_http.rs"]
mod support;
use blinko_core::{
    domain::ai::{AiError, AiFinishReason, AiMessage, AiProviderEvent, AiRequest, AiRole},
    ports::ai::AiProvider,
};
use blinko_infra::ai::OpenAiCompatibleProvider;
use futures_util::StreamExt;
use std::{sync::Arc, time::Duration};
use support::*;
fn input() -> AiRequest {
    AiRequest::new(
        "test-model",
        vec![AiMessage::text(AiRole::User, "test prompt")],
    )
}
fn provider(server: &MockServer, timeout: Duration) -> OpenAiCompatibleProvider {
    OpenAiCompatibleProvider::new(&server.base_url, "synthetic-test-key", timeout).unwrap()
}

#[tokio::test]
async fn normalizes_fragmented_unicode_reasoning_and_trailing_usage_before_done() {
    let wire = format!(
        "{}{}{}{}{}",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"思考\"}}]}\r\n\r\n",
        TEXT,
        FINISH,
        USAGE,
        DONE
    );
    let mut server = mock_server(
        200,
        "text/event-stream; charset=utf-8",
        "",
        Duration::ZERO,
        wire.as_bytes()
            .chunks(1)
            .map(|v| (Duration::ZERO, v.to_vec()))
            .collect(),
        false,
    )
    .await;
    let mut request = input();
    let id = uuid::Uuid::new_v4();
    request.request_id = Some(id);
    request.temperature = Some(0.7);
    request.max_output_tokens = Some(42);
    let events = provider(&server, Duration::from_secs(5))
        .stream(request)
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(&events[0],Ok(AiProviderEvent::ReasoningDelta { text }) if text=="思考"));
    assert!(matches!(&events[1],Ok(AiProviderEvent::TextDelta { text }) if text=="你好"));
    assert!(matches!(&events[2],Ok(AiProviderEvent::Usage(v)) if v.total_tokens==Some(5)));
    assert_eq!(
        events[3],
        Ok(AiProviderEvent::Done {
            finish_reason: AiFinishReason::Stop
        })
    );
    assert_eq!(events.len(), 4);
    let received = (&mut server.received).await.unwrap();
    assert_eq!(received.path, "/v1/chat/completions");
    assert_eq!(
        received.headers["authorization"],
        "Bearer synthetic-test-key"
    );
    assert_eq!(received.headers["x-request-id"], id.to_string());
    let body: serde_json::Value = serde_json::from_slice(&received.body).unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["max_tokens"], 42);
    assert!(
        !String::from_utf8(received.body)
            .unwrap()
            .contains("synthetic-test-key")
    );
}

#[tokio::test]
async fn upstream_status_errors_are_classified_without_response_or_url_leakage() {
    for (status, expected) in [
        (401, AiError::Unauthorized),
        (403, AiError::Forbidden),
        (
            429,
            AiError::RateLimited {
                retry_after: Some(Duration::from_secs(7)),
            },
        ),
        (500, AiError::ProviderUnavailable),
        (503, AiError::ProviderUnavailable),
        (400, AiError::ProviderRejected),
        (302, AiError::ProviderRejected),
    ] {
        let server = mock_server(
            status,
            "application/json",
            "Retry-After: 7\r\nLocation: http://127.0.0.1:1/secret\r\n",
            Duration::ZERO,
            vec![bytes(
                "{\"error\":\"synthetic-test-key private-provider-body\"}",
            )],
            false,
        )
        .await;
        let output = provider(&server, Duration::from_secs(2))
            .stream(input())
            .await;
        let Err(error) = output else {
            panic!("expected error")
        };
        assert_eq!(error, expected);
        let rendered = format!("{error} {error:?}");
        for private in ["synthetic-test-key", "127.0.0.1", "private-provider-body"] {
            assert!(!rendered.contains(private));
        }
    }
}

#[tokio::test]
async fn malformed_json_missing_finish_or_marker_and_tool_output_are_terminal() {
    for (wire, expected) in [
        (format!("{TEXT}data: broken\n\n"), AiError::MalformedStream),
        (format!("{TEXT}{FINISH}"), AiError::MalformedStream),
        (format!("{TEXT}{DONE}"), AiError::MalformedStream),
        (
            format!("{TEXT}data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[]}}}}]}}\n\n"),
            AiError::UnsupportedContent,
        ),
    ] {
        let server = mock_server(
            200,
            "text/event-stream",
            "",
            Duration::ZERO,
            vec![bytes(&wire)],
            false,
        )
        .await;
        let events = provider(&server, Duration::from_secs(2))
            .stream(input())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            events[0],
            Ok(AiProviderEvent::TextDelta {
                text: "你好".to_owned()
            })
        );
        assert_eq!(events[1], Err(expected));
        assert_eq!(events.len(), 2);
    }
    let server = mock_server(
        200,
        "application/json",
        "",
        Duration::ZERO,
        vec![bytes("{}")],
        false,
    )
    .await;
    assert!(matches!(
        provider(&server, Duration::from_secs(2))
            .stream(input())
            .await,
        Err(AiError::MalformedStream)
    ));
}

#[tokio::test]
async fn timeout_spans_setup_and_stream_even_when_keepalives_arrive() {
    let server = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::from_secs(1),
        vec![],
        true,
    )
    .await;
    assert!(matches!(
        provider(&server, Duration::from_millis(80))
            .stream(input())
            .await,
        Err(AiError::Timeout)
    ));
    let parts = (0..20)
        .map(|_| (Duration::from_millis(15), b": keepalive\n\n".to_vec()))
        .collect();
    let server = mock_server(200, "text/event-stream", "", Duration::ZERO, parts, true).await;
    let events = provider(&server, Duration::from_millis(100))
        .stream(input())
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert_eq!(events, vec![Err(AiError::Timeout)]);
}

#[tokio::test]
async fn dropping_setup_future_closes_actual_upstream_socket() {
    let mut server = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::from_secs(5),
        vec![],
        true,
    )
    .await;
    let provider = Arc::new(provider(&server, Duration::from_secs(10)));
    let opening = tokio::spawn(async move { provider.stream(input()).await });
    tokio::time::timeout(Duration::from_secs(2), &mut server.received)
        .await
        .unwrap()
        .unwrap();
    opening.abort();
    let _ = opening.await;
    assert!(
        tokio::time::timeout(Duration::from_secs(2), &mut server.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
}

#[tokio::test]
async fn dropping_output_stream_closes_actual_upstream_socket() {
    let mut server = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let mut output = provider(&server, Duration::from_secs(5))
        .stream(input())
        .await
        .unwrap();
    assert!(matches!(
        output.next().await,
        Some(Ok(AiProviderEvent::TextDelta { .. }))
    ));
    drop(output);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), &mut server.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
}

#[tokio::test]
async fn unavailable_transport_is_safe_and_invalid_configuration_is_rejected() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    drop(listener);
    let provider =
        OpenAiCompatibleProvider::new(&url, "synthetic-test-key", Duration::from_secs(1)).unwrap();
    assert!(matches!(
        provider.stream(input()).await,
        Err(AiError::Transport)
    ));
    for private in ["synthetic-test-key", "127.0.0.1"] {
        assert!(!format!("{provider:?}").contains(private));
    }
    for url in [
        "file:///tmp/private",
        "https://user:private@host/v1",
        "https://host/v1?key=private",
        "https://host/v1#private",
    ] {
        assert!(matches!(
            OpenAiCompatibleProvider::new(url, "", Duration::from_secs(1)),
            Err(AiError::InvalidConfiguration)
        ));
    }
    assert!(matches!(
        OpenAiCompatibleProvider::new(
            "http://localhost/v1",
            "key\nprivate",
            Duration::from_secs(1)
        ),
        Err(AiError::InvalidConfiguration)
    ));
    assert!(matches!(
        OpenAiCompatibleProvider::new("http://localhost/v1", "", Duration::ZERO),
        Err(AiError::InvalidConfiguration)
    ));
}
