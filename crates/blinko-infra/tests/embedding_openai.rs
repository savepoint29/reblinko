#[allow(dead_code)]
#[path = "../../../tests/support/ai_http.rs"]
mod support;
use blinko_core::{
    domain::embedding::{EmbeddingError, EmbeddingRequest},
    ports::embedding::EmbeddingProvider,
};
use blinko_infra::rag::provider::OpenAiEmbeddingProvider;
use std::time::Duration;
use support::*;
fn request() -> EmbeddingRequest {
    EmbeddingRequest {
        model: "fixture".into(),
        dimensions: 2,
        texts: vec!["你好".into(), "second".into()],
    }
}
#[tokio::test]
async fn batch_indices_unicode_dimensions_and_secret_header() {
    let mut server=mock_server(200,"application/json","",Duration::ZERO,vec![bytes(r#"{"model":"fixture","data":[{"index":1,"embedding":[0,1]},{"index":0,"embedding":[1,0]}]}"#)],false).await;
    let provider = OpenAiEmbeddingProvider::new(
        &server.base_url,
        "synthetic-embedding-key",
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(
        provider.embed(request()).await.unwrap(),
        vec![vec![1.0, 0.0], vec![0.0, 1.0]]
    );
    let r = (&mut server.received).await.unwrap();
    assert_eq!(r.path, "/v1/embeddings");
    assert_eq!(r.headers["authorization"], "Bearer synthetic-embedding-key");
    let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(body["input"][0], "你好");
    assert_eq!(body["dimensions"], 2);
}
#[tokio::test]
async fn rejects_invalid_vectors_indices_and_model_without_leaking_response() {
    for body in [
        r#"{"data":[{"index":0,"embedding":[1,0]}]}"#,
        r#"{"data":[{"index":0,"embedding":[1,0]},{"index":0,"embedding":[0,1]}]}"#,
        r#"{"model":"other","data":[{"index":0,"embedding":[1,0]},{"index":1,"embedding":[0,1]}]}"#,
        r#"{"data":[{"index":0,"embedding":[0,0]},{"index":1,"embedding":[1,0]}]}"#,
        r#"{"data":[{"index":0,"embedding":[1]},{"index":1,"embedding":[1,0]}]}"#,
    ] {
        let server = mock_server(
            200,
            "application/json",
            "",
            Duration::ZERO,
            vec![bytes(body)],
            false,
        )
        .await;
        let p = OpenAiEmbeddingProvider::new(&server.base_url, "", Duration::from_secs(2)).unwrap();
        assert_eq!(
            p.embed(request()).await.unwrap_err(),
            EmbeddingError::InvalidResponse
        );
    }
}
#[tokio::test]
async fn timeout_rate_limit_and_redirect_are_sanitized() {
    for (status, error) in [
        (429, EmbeddingError::RateLimited),
        (500, EmbeddingError::ProviderUnavailable),
        (302, EmbeddingError::ProviderUnavailable),
    ] {
        let server = mock_server(
            status,
            "application/json",
            "Location: https://invalid.example/\r\n",
            Duration::ZERO,
            vec![bytes("synthetic-embedding-key")],
            false,
        )
        .await;
        let p = OpenAiEmbeddingProvider::new(&server.base_url, "", Duration::from_secs(2)).unwrap();
        let actual = p.embed(request()).await.unwrap_err();
        assert_eq!(actual, error);
        assert!(!actual.to_string().contains("key"));
    }
    let server = mock_server(
        200,
        "application/json",
        "",
        Duration::from_millis(200),
        vec![],
        false,
    )
    .await;
    let p = OpenAiEmbeddingProvider::new(&server.base_url, "", Duration::from_millis(30)).unwrap();
    assert_eq!(
        p.embed(request()).await.unwrap_err(),
        EmbeddingError::Timeout
    );
}
