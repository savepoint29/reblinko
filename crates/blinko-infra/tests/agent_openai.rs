#[allow(dead_code)] // Shared fixture also exports text-only protocol helpers.
#[path = "../../../tests/support/ai_http.rs"]
mod support;
use blinko_core::{
    application::agent::{round::AgentRoundAssembler, tools::builtin_tool_definitions},
    domain::{
        agent::{AgentFinishReason, AgentMessage, AgentProviderEvent, AgentRequest},
        ai::AiError,
    },
    ports::agent::AgentProvider,
};
use blinko_infra::ai::OpenAiCompatibleProvider;
use futures_util::StreamExt;
use std::time::Duration;
use support::*;
fn input() -> AgentRequest {
    AgentRequest {
        model: "test-agent".into(),
        messages: vec![AgentMessage::User("hi".into())],
        tools: builtin_tool_definitions(),
        temperature: Some(0.3),
        max_output_tokens: 77,
    }
}
#[tokio::test]
async fn fragmented_calls_and_reasoning_preserve_wire_budget() {
    let wire = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"思考\",\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"notes_search\",\"arguments\":\"{\\\"query\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"你好\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3,\"total_tokens\":8}}\n\n",
        "data: [DONE]\n\n"
    );
    let mut server = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        wire.as_bytes()
            .chunks(1)
            .map(|x| (Duration::ZERO, x.to_vec()))
            .collect(),
        false,
    )
    .await;
    let provider =
        OpenAiCompatibleProvider::new(&server.base_url, "test-key", Duration::from_secs(5))
            .unwrap();
    let events = AgentProvider::stream(&provider, input())
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    let mut assembler = AgentRoundAssembler::new();
    let mut round = None;
    for event in events {
        if let Some(value) = assembler.push(event.unwrap()).unwrap() {
            round = Some(value);
        }
    }
    let round = round.unwrap();
    assert_eq!(round.reasoning, "思考");
    assert_eq!(
        round.calls[0].arguments,
        serde_json::json!({"query":"你好"})
    );
    assert_eq!(round.finish_reason, AgentFinishReason::ToolCalls);
    assert_eq!(round.usage.total_tokens, Some(8));
    let received = (&mut server.received).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&received.body).unwrap();
    assert_eq!(body["model"], "test-agent");
    assert_eq!(body["max_tokens"], 77);
    assert_eq!(body["tools"][0]["function"]["name"], "notes_search");
    assert_eq!(received.headers["authorization"], "Bearer test-key");
}
#[tokio::test]
async fn premature_eof_cannot_complete_a_tool_round() {
    let wire = b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
    let server = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![(Duration::ZERO, wire.to_vec())],
        false,
    )
    .await;
    let provider =
        OpenAiCompatibleProvider::new(&server.base_url, "", Duration::from_secs(2)).unwrap();
    let events = AgentProvider::stream(&provider, input())
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(&events[0],Ok(AgentProviderEvent::TextDelta(text)) if text=="partial"));
    assert_eq!(events.last(), Some(&Err(AiError::MalformedStream)));
}

#[tokio::test]
async fn owned_tool_stream_drop_closes_socket() {
    let mut server = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![(
            Duration::ZERO,
            b"data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n".to_vec(),
        )],
        true,
    )
    .await;
    let provider =
        OpenAiCompatibleProvider::new(&server.base_url, "", Duration::from_secs(5)).unwrap();
    let mut output = AgentProvider::stream(&provider, input()).await.unwrap();
    assert!(matches!(
        output.next().await,
        Some(Ok(AgentProviderEvent::TextDelta(_)))
    ));
    drop(output);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), &mut server.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
}
