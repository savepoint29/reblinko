#[path = "../../../tests/support/ai_http.rs"]
#[allow(dead_code)]
mod fixture;
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::{ai::config, config::AppConfig, postgres::Database};
use blinko_native::{ai, ai_config};
use fixture::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;
fn req(method: &str, path: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}
async fn call(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app.clone().oneshot(req(method, path, body)).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}
#[tokio::test]
async fn management_requires_superadmin_before_touching_database() {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgresql://unused@127.0.0.1:1/unused")
        .unwrap();
    for (context, expected) in [
        (
            RequestContext::anonymous(Uuid::nil()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            RequestContext::authenticated(Uuid::nil(), 1, "user"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let app: Router = ai_config::router(blinko_native::DatabaseHandle::Postgres(pool.clone()))
            .layer(Extension(context));
        for (method, path) in [
            ("GET", "/api/v2/ai/config"),
            ("PUT", "/api/v2/ai/config"),
            ("POST", "/api/v2/ai/test"),
        ] {
            assert_eq!(call(&app, method, path, json!({})).await.0, expected);
        }
    }
}
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL PostgreSQL database"]
async fn persisted_configuration_is_secret_safe_live_and_testable() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    config::initialize(database.pool()).await.unwrap();
    let app: Router = ai_config::router(blinko_native::DatabaseHandle::Postgres(
        database.pool().clone(),
    ))
    .merge(ai::saved_router(blinko_native::DatabaseHandle::Postgres(
        database.pool().clone(),
    )))
    .layer(Extension(RequestContext::authenticated(
        Uuid::nil(),
        1,
        "superadmin",
    )));
    let mut upstream = mock_server(200, "text/event-stream", "", Duration::ZERO, vec![bytes("data: {\"choices\":[{\"delta\":{\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")], false).await;
    let mut body = json!({"enabled":true,"protocol":"openai-compatible","base_url":upstream.base_url,"model":"saved-model","api_key":"SECRET-P64-KEY","timeout_ms":60000});
    let (status, result) = call(&app, "PUT", "/api/v2/ai/config", body.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["has_api_key"], true);
    assert!(!result.to_string().contains("SECRET"));
    assert!(result.get("api_key").is_none());
    assert_eq!(
        call(&app, "POST", "/api/v2/ai/test", json!({})).await.1["success"],
        true
    );
    let captured = (&mut upstream.received).await.unwrap();
    assert!(
        String::from_utf8(captured.body)
            .unwrap()
            .contains("saved-model")
    );
    body.as_object_mut().unwrap().remove("api_key");
    body["enabled"] = json!(false);
    assert_eq!(
        call(&app, "PUT", "/api/v2/ai/config", body.clone()).await.1["has_api_key"],
        true
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/v2/ai/summarize",
            json!({"text":"hello"})
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // A new database connection + bootstrap keeps saved settings, including disabled state.
    let restarted = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    config::initialize(restarted.pool()).await.unwrap();
    assert!(!config::load(restarted.pool()).await.unwrap().enabled);
    body["api_key"] = json!("");
    assert_eq!(
        call(&app, "PUT", "/api/v2/ai/config", body.clone()).await.1["has_api_key"],
        false
    );
    body["api_key"] = json!("NEXT-SECRET");
    body["model"] = json!("new-model");
    body["enabled"] = json!(true);
    assert_eq!(
        call(&app, "PUT", "/api/v2/ai/config", body.clone()).await.0,
        StatusCode::OK
    );
    let mut fresh = mock_server(200, "text/event-stream", "", Duration::ZERO, vec![bytes("data: {\"choices\":[{\"delta\":{\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")], false).await;
    body["base_url"] = json!(fresh.base_url);
    assert_eq!(
        call(&app, "PUT", "/api/v2/ai/config", body.clone()).await.0,
        StatusCode::OK
    );
    // Malformed/unsupported config is rejected atomically and errors never echo secrets.
    for (field, value) in [
        ("protocol", json!("anthropic")),
        ("base_url", json!("https://user:SECRET@host/v1")),
        ("timeout_ms", json!(0)),
        ("api_key", json!("SECRET\nKEY")),
        ("model", json!("")),
    ] {
        let mut invalid = body.clone();
        invalid[field] = value;
        let (status, result) = call(&app, "PUT", "/api/v2/ai/config", invalid).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!result.to_string().contains("SECRET"));
        assert_eq!(
            config::load(database.pool()).await.unwrap().model,
            "new-model"
        );
    }
    let summary = call(
        &app,
        "POST",
        "/api/v2/ai/summarize",
        json!({"text":"hello"}),
    )
    .await;
    assert_eq!(summary.0, StatusCode::OK);
    assert!(
        String::from_utf8((&mut fresh.received).await.unwrap().body)
            .unwrap()
            .contains("new-model")
    );
    // Test endpoint maps upstream errors and exposes no provider body.
    for (code, payload, expected) in [
        (429, "RAW-SECRET", StatusCode::TOO_MANY_REQUESTS),
        (500, "RAW-SECRET", StatusCode::BAD_GATEWAY),
        (200, "data: not-json\n\n", StatusCode::BAD_GATEWAY),
    ] {
        let server = mock_server(
            code,
            "text/event-stream",
            "",
            Duration::ZERO,
            vec![bytes(payload)],
            false,
        )
        .await;
        body["base_url"] = json!(server.base_url);
        call(&app, "PUT", "/api/v2/ai/config", body.clone()).await;
        let (status, result) = call(&app, "POST", "/api/v2/ai/test", json!({})).await;
        assert_eq!(status, expected);
        assert!(!result.to_string().contains("RAW-SECRET"));
    }
    let server = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::from_secs(2),
        vec![bytes("data: [DONE]\n\n")],
        false,
    )
    .await;
    body["base_url"] = json!(server.base_url);
    body["timeout_ms"] = json!(1000);
    call(&app, "PUT", "/api/v2/ai/config", body).await;
    assert_eq!(
        call(&app, "POST", "/api/v2/ai/test", json!({})).await.0,
        StatusCode::GATEWAY_TIMEOUT
    );
    // Disconnecting an actual downstream HTTP test request closes the provider socket.
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        )],
        true,
    )
    .await;
    let mut config = config::load(database.pool()).await.unwrap();
    config.base_url = upstream.base_url.clone();
    config.timeout_ms = 10000;
    config::update(database.pool(), config, None).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = tokio::spawn(async move {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://{address}/api/v2/ai/test"))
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
