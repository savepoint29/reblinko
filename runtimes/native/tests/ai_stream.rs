#[path = "../../../tests/support/ai_http.rs"]
#[allow(dead_code)]
mod fixture;
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::ai::OpenAiCompatibleProvider;
use blinko_native::ai::{self, AiRuntime};
use fixture::*;
use http_body_util::BodyExt;
use std::{sync::Arc, time::Duration};
use tower::ServiceExt;
use uuid::Uuid;
fn app(base: &str, timeout: Duration) -> Router {
    let provider = OpenAiCompatibleProvider::new(base, "private-test-key", timeout).unwrap();
    ai::router(Some(AiRuntime::new(Arc::new(provider), "configured-model"))).layer(Extension(
        RequestContext::authenticated(Uuid::nil(), 1, "user"),
    ))
}
fn request(body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/v2/ai/chat/stream")
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}
const INPUT: &str = r#"{"messages":[{"role":"user","content":"hello"}]}"#;
#[tokio::test]
async fn normalizes_provider_events_and_uses_configured_model() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![
            bytes("data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n"),
            bytes(TEXT),
            bytes(USAGE),
            bytes(FINISH),
            bytes(DONE),
        ],
        false,
    )
    .await;
    let response = app(&upstream.base_url, Duration::from_secs(2))
        .oneshot(request(INPUT))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["cache-control"],
        "no-cache, no-transform"
    );
    let text = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    let names: Vec<_> = text
        .lines()
        .filter_map(|v| v.strip_prefix("event: "))
        .collect();
    assert_eq!(names, vec!["start", "reasoning", "delta", "usage", "done"]);
    assert!(text.contains("你好"));
    assert!(text.contains("00000000-0000-0000-0000-000000000000"));
    assert!(!text.contains("choices"));
    assert!(!text.contains("private-test-key"));
    let captured = (&mut upstream.received).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&captured.body).unwrap();
    assert_eq!(body["model"], "configured-model");
}
#[tokio::test]
async fn rejects_auth_disabled_and_invalid_inputs_before_opening_provider() {
    let anonymous: Router =
        ai::router(None).layer(Extension(RequestContext::anonymous(Uuid::nil())));
    assert_eq!(
        anonymous.oneshot(request(INPUT)).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let disabled: Router = ai::router(None).layer(Extension(RequestContext::authenticated(
        Uuid::nil(),
        1,
        "user",
    )));
    assert_eq!(
        disabled.oneshot(request(INPUT)).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    for body in [
        r#"{"messages":[]}"#,
        r#"{"messages":[{"role":"tool","content":"x"}]}"#,
        r#"{"messages":[{"role":"user","content":"x"}],"temperature":3}"#,
        r#"{"messages":[{"role":"user","content":"x"}],"api_key":"secret"}"#,
    ] {
        let response = app("http://127.0.0.1:1/v1", Duration::from_secs(1))
            .oneshot(request(body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
#[tokio::test]
async fn upstream_errors_are_terminal_safe_sse() {
    for (status, parts, code) in [
        (429, vec![bytes("secret-body")], "rate_limited"),
        (500, vec![bytes("secret-body")], "provider_unavailable"),
        (
            200,
            vec![bytes(TEXT), bytes("data: invalid-secret\n\n")],
            "malformed_stream",
        ),
    ] {
        let upstream = mock_server(
            status,
            "text/event-stream",
            "Retry-After: 2\r\n",
            Duration::ZERO,
            parts,
            false,
        )
        .await;
        let response = app(&upstream.base_url, Duration::from_secs(2))
            .oneshot(request(INPUT))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let text = String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(text.contains("event: start"));
        assert_eq!(text.matches("event: error").count(), 1);
        assert!(text.contains(code));
        assert!(!text.contains("event: done"));
        assert!(!text.contains("secret"));
    }
}
#[tokio::test]
async fn actual_native_client_disconnect_cancels_setup_and_stream() {
    for opening in [true, false] {
        let mut upstream = mock_server(
            200,
            "text/event-stream",
            "",
            if opening {
                Duration::from_secs(10)
            } else {
                Duration::ZERO
            },
            vec![bytes(TEXT)],
            true,
        )
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = app(&upstream.base_url, Duration::from_secs(20));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://{address}/api/v2/ai/chat/stream"))
            .header("content-type", "application/json")
            .body(INPUT)
            .send()
            .await
            .unwrap();
        let mut received = String::new();
        while !received.contains(if opening {
            "event: start"
        } else {
            "event: delta"
        }) {
            let part = tokio::time::timeout(Duration::from_secs(2), response.chunk())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            received.push_str(std::str::from_utf8(&part).unwrap());
        }
        tokio::time::timeout(Duration::from_secs(2), &mut upstream.received)
            .await
            .unwrap()
            .unwrap();
        drop(response);
        assert!(
            tokio::time::timeout(Duration::from_secs(3), &mut upstream.disconnected)
                .await
                .unwrap()
                .unwrap()
        );
        task.abort();
    }
}

#[tokio::test]
async fn native_timeout_has_one_terminal_error_and_releases_connection() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let response = app(&upstream.base_url, Duration::from_millis(150))
        .oneshot(request(INPUT))
        .await
        .unwrap();
    let text = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("event: delta"));
    assert_eq!(text.matches("event: error").count(), 1);
    assert!(text.contains("\"code\":\"timeout\""));
    assert!(!text.contains("event: done"));
    assert!(
        tokio::time::timeout(Duration::from_secs(2), &mut upstream.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
}

fn feature_request(path: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}
#[tokio::test]
async fn all_writing_actions_share_prompt_service_and_normalized_sse() {
    for action in [
        "rewrite",
        "continue",
        "shorten",
        "expand",
        "summarize",
        "translate",
    ] {
        let mut upstream = mock_server(
            200,
            "text/event-stream",
            "",
            Duration::ZERO,
            vec![bytes(TEXT), bytes(FINISH), bytes(DONE)],
            false,
        )
        .await;
        let body = serde_json::json!({"action":action,"text":"  source text  "});
        let response = app(&upstream.base_url, Duration::from_secs(2))
            .oneshot(feature_request(
                "/api/v2/ai/write/stream",
                &body.to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let text = String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(text.contains("event: delta"));
        assert!(text.contains("event: done"));
        let captured = (&mut upstream.received).await.unwrap();
        let input: serde_json::Value = serde_json::from_slice(&captured.body).unwrap();
        assert_eq!(input["messages"][0]["role"], "system");
        assert_eq!(input["messages"][1]["content"], "  source text  ");
        assert_eq!(input["model"], "configured-model");
    }
}
#[tokio::test]
async fn summary_returns_text_usage_and_finish_only_after_completion() {
    let upstream=mock_server(200,"text/event-stream","",Duration::ZERO,vec![bytes("data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"private reasoning\"}}]}\n\n"),bytes(TEXT),bytes(FINISH),bytes(USAGE),bytes(DONE)],false).await;
    let response = app(&upstream.base_url, Duration::from_secs(2))
        .oneshot(feature_request(
            "/api/v2/ai/summarize",
            r#"{"text":"source","max_output_tokens":16}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let data = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(json["text"], "你好");
    assert_eq!(json["usage"]["total_tokens"], 5);
    assert_eq!(json["finish_reason"], "stop");
    assert!(!String::from_utf8_lossy(&data).contains("reasoning"));
}
#[tokio::test]
async fn summary_failures_never_return_partial_success_or_provider_body() {
    for (status, parts, expected) in [
        (
            429,
            vec![bytes("private-secret")],
            StatusCode::TOO_MANY_REQUESTS,
        ),
        (500, vec![bytes("private-secret")], StatusCode::BAD_GATEWAY),
        (200, vec![bytes(TEXT)], StatusCode::BAD_GATEWAY),
    ] {
        let upstream = mock_server(
            status,
            "text/event-stream",
            "Retry-After: 3\r\n",
            Duration::ZERO,
            parts,
            false,
        )
        .await;
        let response = app(&upstream.base_url, Duration::from_secs(2))
            .oneshot(feature_request(
                "/api/v2/ai/summarize",
                r#"{"text":"source"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if status == 429 {
            assert_eq!(response.headers()["retry-after"], "3");
        }
        let data = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert!(json["error"].is_string());
        assert!(json.get("text").is_none());
        assert!(!String::from_utf8_lossy(&data).contains("private-secret"));
    }
    let upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let response = app(&upstream.base_url, Duration::from_millis(150))
        .oneshot(feature_request(
            "/api/v2/ai/summarize",
            r#"{"text":"source"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
}
#[tokio::test]
async fn feature_routes_reject_auth_disabled_unknown_actions_and_invalid_text() {
    for (path, body) in [
        (
            "/api/v2/ai/write/stream",
            r#"{"action":"rewrite","text":"source"}"#,
        ),
        ("/api/v2/ai/summarize", r#"{"text":"source"}"#),
    ] {
        let anonymous: Router =
            ai::router(None).layer(Extension(RequestContext::anonymous(Uuid::nil())));
        assert_eq!(
            anonymous
                .oneshot(feature_request(path, body))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let disabled: Router = ai::router(None).layer(Extension(RequestContext::authenticated(
            Uuid::nil(),
            1,
            "user",
        )));
        assert_eq!(
            disabled
                .oneshot(feature_request(path, body))
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    for (path, body) in [
        (
            "/api/v2/ai/write/stream",
            r#"{"action":"tool","text":"source"}"#,
        ),
        (
            "/api/v2/ai/write/stream",
            r#"{"action":"rewrite","text":" "}"#,
        ),
        (
            "/api/v2/ai/write/stream",
            r#"{"action":"translate","text":"source","target_language":" "}"#,
        ),
        (
            "/api/v2/ai/write/stream",
            r#"{"action":"rewrite","text":"source","target_language":"English"}"#,
        ),
        ("/api/v2/ai/summarize", r#"{"text":" "}"#),
        (
            "/api/v2/ai/summarize",
            r#"{"text":"source","max_output_tokens":0}"#,
        ),
        (
            "/api/v2/ai/summarize",
            r#"{"text":"source","api_key":"secret"}"#,
        ),
    ] {
        assert_eq!(
            app("http://127.0.0.1:1/v1", Duration::from_secs(1))
                .oneshot(feature_request(path, body))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
}
#[tokio::test]
async fn disconnect_while_summary_is_collecting_closes_actual_upstream() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = app(&upstream.base_url, Duration::from_secs(20));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = tokio::spawn(async move {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://{address}/api/v2/ai/summarize"))
            .header("content-type", "application/json")
            .body(r#"{"text":"source"}"#)
            .send()
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), &mut upstream.received)
        .await
        .unwrap()
        .unwrap();
    client.abort();
    let _ = client.await;
    let closed = tokio::time::timeout(Duration::from_secs(3), &mut upstream.disconnected).await;
    server.abort();
    assert!(closed.unwrap().unwrap());
}
