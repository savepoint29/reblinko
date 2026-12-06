#[path = "../../../tests/support/ai_http.rs"]
#[allow(dead_code)]
mod fixture;
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::{
    RequestContext, domain::conversations::*, ports::conversations::ConversationRepository,
};
use blinko_infra::{
    config::AppConfig, conversations::PostgresConversationRepository, postgres::Database,
};
use fixture::*;
use http_body_util::BodyExt;
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;
async fn setup(base: &str) -> (Router, PostgresConversationRepository, i64, StoredRun) {
    setup_with_timeout(base, 5000).await
}
async fn setup_with_timeout(
    base: &str,
    timeout_ms: u64,
) -> (Router, PostgresConversationRepository, i64, StoredRun) {
    let mut c = AppConfig::from_env().unwrap();
    c.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&c).await.unwrap();
    db.migrate().await.unwrap();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(Uuid::new_v4().to_string())
            .fetch_one(db.pool())
            .await
            .unwrap();
    let config = blinko_infra::ai::config::ProviderConfig {
        enabled: true,
        base_url: base.into(),
        protocol: "openai-compatible".into(),
        api_key: "private-fixture-key".into(),
        model: "fixture-model".into(),
        timeout_ms,
    };
    sqlx::query("DELETE FROM config WHERE key IN ('p6.ai.provider.v1','p_ai.catalog.v1')")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO config(key,config) VALUES('p6.ai.provider.v1',$1)")
        .bind(serde_json::to_value(config).unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    blinko_infra::ai::catalog::initialize(db.pool())
        .await
        .unwrap();
    let repo = PostgresConversationRepository::new(db.pool().clone());
    let owner = i64::from(owner);
    let c = repo
        .create(owner, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = repo
        .create_run(
            owner,
            c.id,
            CreateRunInput {
                model_id: None,
                run_id: Uuid::new_v4(),
                text: "hello".into(),
                expected_version: 0,
                parameters: GenerationParameters::default(),
            },
        )
        .await
        .unwrap();
    let app = blinko_native::conversations::router(
        blinko_native::DatabaseHandle::Postgres(db.pool().clone()).conversation_repository(),
        blinko_native::DatabaseHandle::Postgres(db.pool().clone()),
    )
    .layer(Extension(RequestContext::authenticated(
        Uuid::new_v4(),
        owner,
        "user",
    )));
    (app, repo, owner, run)
}
fn stream_request(id: Uuid) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/v2/ai/runs/{id}/stream"))
        .body(Body::empty())
        .unwrap()
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn persist_before_emit_and_duplicate_claim() {
    let upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT), bytes(USAGE), bytes(FINISH), bytes(DONE)],
        false,
    )
    .await;
    let (app, r, owner, run) = setup(&upstream.base_url).await;
    let response = app.clone().oneshot(stream_request(run.id)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut text = String::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.unwrap();
        if let Some(b) = frame.data_ref() {
            text.push_str(std::str::from_utf8(b).unwrap());
            if text.contains("event: delta") {
                let msgs = r
                    .messages(owner, run.conversation_id, None, 100)
                    .await
                    .unwrap();
                assert!(
                    msgs.items[1].content.contains("你好"),
                    "checkpoint must precede displayed delta"
                );
            }
        }
    }
    assert!(text.contains("event: done"));
    assert!(!text.contains("private-fixture-key"));
    assert_eq!(
        r.get_run(owner, run.id).await.unwrap().status,
        RunStatus::Completed
    );
    let model: String = sqlx::query_scalar("SELECT model FROM ai_runs WHERE id=$1")
        .bind(run.id)
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(model, "fixture-model");
    assert_eq!(
        app.oneshot(stream_request(run.id)).await.unwrap().status(),
        StatusCode::CONFLICT
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn drop_closes_upstream_socket() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let (app, r, owner, run) = setup(&upstream.base_url).await;
    let response = app.oneshot(stream_request(run.id)).await.unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.into_body();
    while let Some(f) = body.frame().await {
        let f = f.unwrap();
        if f.data_ref()
            .is_some_and(|b| String::from_utf8_lossy(b).contains("event: delta"))
        {
            break;
        }
    }
    drop(body);
    assert!(
        tokio::time::timeout(Duration::from_secs(3), &mut upstream.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
    for _ in 0..40 {
        if !r.get_run(owner, run.id).await.unwrap().status.is_running() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("disconnect did not finalize run");
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn cancel_other_runtime_stops_upstream() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let (app, r, owner, run) = setup(&upstream.base_url).await;
    let response = app.oneshot(stream_request(run.id)).await.unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.into_body();
    while let Some(f) = body.frame().await {
        let f = f.unwrap();
        if f.data_ref()
            .is_some_and(|b| String::from_utf8_lossy(b).contains("event: delta"))
        {
            break;
        }
    }
    r.cancel(owner, run.id).await.unwrap();
    let rest = tokio::time::timeout(Duration::from_millis(1500), body.collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    assert!(String::from_utf8_lossy(&rest).contains("cancelled"));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut upstream.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn classified_provider_errors_are_safe() {
    let upstream = mock_server(
        429,
        "application/json",
        "Retry-After: 1\r\n",
        Duration::ZERO,
        vec![bytes("private-provider-body")],
        false,
    )
    .await;
    let (app, r, owner, run) = setup(&upstream.base_url).await;
    let response = app.oneshot(stream_request(run.id)).await.unwrap();
    let b = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&b);
    assert!(
        text.contains("rate_limited"),
        "must retain typed failure, got {text}"
    );
    assert!(text.contains("1000"));
    assert!(!text.contains("private-provider-body"));
    assert_eq!(
        r.get_run(owner, run.id).await.unwrap().status,
        RunStatus::Failed
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn empty_notes_skips_model() {
    let embedding = mock_server(
        200,
        "application/json",
        "",
        Duration::ZERO,
        vec![bytes(r#"{"data":[{"index":0,"embedding":[1,0]}]}"#)],
        false,
    )
    .await;
    let (app, r, owner, run) = setup("http://127.0.0.1:9/v1").await;
    sqlx::query("UPDATE ai_conversations SET mode='notes' WHERE id=$1")
        .bind(run.conversation_id)
        .execute(&r.pool)
        .await
        .unwrap();
    let g:i64=sqlx::query_scalar("INSERT INTO rag_generations(state,base_url,model,dimensions,timeout_ms) VALUES('active',$1,'fixture-embedding',2,5000) RETURNING id").bind(&embedding.base_url).fetch_one(&r.pool).await.unwrap();
    sqlx::query("UPDATE rag_settings SET enabled=true,active_generation=$1,desired_generation=$1")
        .bind(g)
        .execute(&r.pool)
        .await
        .unwrap();
    let response = app.oneshot(stream_request(run.id)).await.unwrap();
    let b = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&b);
    assert!(text.contains("No matching notes"));
    assert!(text.contains("sources"));
    assert_eq!(
        r.get_run(owner, run.id).await.unwrap().status,
        RunStatus::Completed
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn db_failure_stops_provider() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let (app, r, _, run) = setup(&upstream.base_url).await;
    let response = app.oneshot(stream_request(run.id)).await.unwrap();
    let mut body = response.into_body();
    while let Some(f) = body.frame().await {
        let f = f.unwrap();
        if f.data_ref()
            .is_some_and(|b| String::from_utf8_lossy(b).contains("event: delta"))
        {
            break;
        }
    }
    sqlx::query("ALTER TABLE ai_messages RENAME TO ai_messages_fault_fixture")
        .execute(&r.pool)
        .await
        .unwrap();
    r.cancel(0, run.id).await.err();
    sqlx::query("UPDATE ai_runs SET cancel_requested=true WHERE id=$1")
        .bind(run.id)
        .execute(&r.pool)
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), body.collect()).await;
    sqlx::query("ALTER TABLE ai_messages_fault_fixture RENAME TO ai_messages")
        .execute(&r.pool)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&result.unwrap().unwrap().to_bytes()).into_owned();
    assert!(text.contains("history_unavailable"));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut upstream.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn provider_terminal_matrix_and_restart_do_not_retry() {
    for (status, parts, expected) in [
        (
            500,
            vec![bytes("hidden upstream body")],
            "provider_unavailable",
        ),
        (200, vec![bytes(TEXT)], "malformed_stream"),
        (
            200,
            vec![
                bytes("data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"),
                bytes("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n"),
                bytes(DONE),
            ],
            "length",
        ),
    ] {
        let upstream = mock_server(
            status,
            "text/event-stream",
            "",
            Duration::ZERO,
            parts,
            false,
        )
        .await;
        let (app, r, owner, run) = setup(&upstream.base_url).await;
        let b = app
            .clone()
            .oneshot(stream_request(run.id))
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let text = String::from_utf8_lossy(&b);
        assert!(text.contains(expected), "expected {expected}: {text}");
        assert!(!text.contains("hidden upstream body"));
        let state = r.get_run(owner, run.id).await.unwrap();
        assert!(!state.status.is_running());
        assert_eq!(
            app.oneshot(stream_request(run.id)).await.unwrap().status(),
            409
        );
    }
    let (app, r, owner, run) = setup("http://127.0.0.1:9/v1").await;
    sqlx::query("UPDATE ai_runs SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(run.id)
        .execute(&r.pool)
        .await
        .unwrap();
    assert_eq!(
        r.get_run(owner, run.id).await.unwrap().status,
        RunStatus::Interrupted
    );
    assert_eq!(
        app.oneshot(stream_request(run.id)).await.unwrap().status(),
        409
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn timeout_closes_provider_before_terminal() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT)],
        true,
    )
    .await;
    let (app, r, owner, run) = setup_with_timeout(&upstream.base_url, 1000).await;
    let response = app.oneshot(stream_request(run.id)).await.unwrap();
    let bytes = tokio::time::timeout(Duration::from_secs(4), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    assert!(String::from_utf8_lossy(&bytes).contains("timeout"));
    assert_eq!(
        r.get_run(owner, run.id).await.unwrap().status,
        RunStatus::Failed
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut upstream.disconnected)
            .await
            .unwrap()
            .unwrap()
    );
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn locked_checkpoint_and_terminal_stop_io_with_bounded_history_wait() {
    for terminal in [false, true] {
        let mut upstream = mock_server(
            200,
            "text/event-stream",
            "",
            Duration::ZERO,
            vec![
                bytes(TEXT),
                (
                    Duration::from_millis(200),
                    if terminal {
                        format!("{FINISH}{DONE}")
                    } else {
                        TEXT.into()
                    }
                    .into_bytes(),
                ),
            ],
            true,
        )
        .await;
        let (app, r, owner, run) = setup_with_timeout(&upstream.base_url, 60000).await;
        let response = app.oneshot(stream_request(run.id)).await.unwrap();
        let mut body = response.into_body();
        while let Some(frame) = body.frame().await {
            if frame
                .unwrap()
                .data_ref()
                .is_some_and(|b| String::from_utf8_lossy(b).contains("event: delta"))
            {
                break;
            }
        }
        let token: Uuid = sqlx::query_scalar("SELECT lease_token FROM ai_runs WHERE id=$1")
            .bind(run.id)
            .fetch_one(&r.pool)
            .await
            .unwrap();
        let mut blocker = r.pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM ai_messages WHERE run_id=$1 AND role='assistant' FOR UPDATE")
            .bind(run.id)
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        let collected = tokio::time::timeout(Duration::from_secs(3), body.collect()).await;
        assert!(
            collected.is_ok(),
            "blocked checkpoint/terminal must not hang the response (terminal={terminal})"
        );
        let tail = collected.unwrap().unwrap().to_bytes();
        assert!(
            !String::from_utf8_lossy(&tail).contains("event: delta"),
            "uncommitted delta must not escape"
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(1), &mut upstream.disconnected)
                .await
                .unwrap()
                .unwrap(),
            "blocked history must release provider"
        );
        blocker.rollback().await.unwrap();
        sqlx::query("UPDATE ai_runs SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1 AND status='running'").bind(run.id).execute(&r.pool).await.unwrap();
        assert!(!r.get_run(owner, run.id).await.unwrap().status.is_running());
        assert_eq!(
            r.messages(owner, run.conversation_id, None, 100)
                .await
                .unwrap()
                .items[1]
                .content,
            "你好"
        );
        assert!(
            r.checkpoint(
                &RunLease {
                    run_id: run.id,
                    token
                },
                "late",
                ""
            )
            .await
            .is_err()
        );
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn revision_change_before_claim_is_terminal_without_io() {
    for notes in [false, true] {
        let mut model = mock_server(
            200,
            "text/event-stream",
            "",
            Duration::ZERO,
            vec![bytes(TEXT), bytes(FINISH), bytes(DONE)],
            false,
        )
        .await;
        let mut embedding = mock_server(
            200,
            "application/json",
            "",
            Duration::ZERO,
            vec![bytes(r#"{"data":[{"index":0,"embedding":[1,0]}]}"#)],
            false,
        )
        .await;
        let (app, r, owner, run) = setup(&model.base_url).await;
        blinko_infra::ai::catalog::initialize(&r.pool)
            .await
            .unwrap();
        if notes {
            sqlx::query("UPDATE ai_conversations SET mode='notes' WHERE id=$1")
                .bind(run.conversation_id)
                .execute(&r.pool)
                .await
                .unwrap();
            let g:i64=sqlx::query_scalar("INSERT INTO rag_generations(state,base_url,model,dimensions,timeout_ms) VALUES('active',$1,'fixture-embedding',2,5000) RETURNING id").bind(&embedding.base_url).fetch_one(&r.pool).await.unwrap();
            sqlx::query(
                "UPDATE rag_settings SET enabled=true,active_generation=$1,desired_generation=$1",
            )
            .bind(g)
            .execute(&r.pool)
            .await
            .unwrap();
        }
        let c = blinko_infra::ai::catalog::load(&r.pool)
            .await
            .unwrap()
            .definition;
        blinko_infra::ai::catalog::save(&r.pool, c.revision, c, Default::default())
            .await
            .unwrap();
        let response = app.oneshot(stream_request(run.id)).await.unwrap();
        let text = response.into_body().collect().await.unwrap().to_bytes();
        assert!(
            String::from_utf8_lossy(&text).contains("configuration_changed"),
            "changed configuration must produce its safe terminal code"
        );
        let persisted = r.get_run(owner, run.id).await.unwrap();
        assert_eq!(persisted.status, RunStatus::Failed);
        assert_eq!(persisted.error.as_deref(), Some("configuration_changed"));
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut model.received)
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut embedding.received)
                .await
                .is_err()
        );
    }
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn config_change_after_snapshot_keeps_original_provider() {
    let mut first = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![
            bytes(TEXT),
            (
                Duration::from_millis(600),
                format!("{FINISH}{DONE}").into_bytes(),
            ),
        ],
        false,
    )
    .await;
    let mut second = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT), bytes(FINISH), bytes(DONE)],
        false,
    )
    .await;
    let (app, r, owner, run) = setup(&first.base_url).await;
    let response = app.clone().oneshot(stream_request(run.id)).await.unwrap();
    let mut body = response.into_body();
    while let Some(frame) = body.frame().await {
        if frame
            .unwrap()
            .data_ref()
            .is_some_and(|b| String::from_utf8_lossy(b).contains("event: delta"))
        {
            break;
        }
    }
    let captured = (&mut first.received).await.unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&captured.body).unwrap();
    assert_eq!(payload["model"], "fixture-model");
    assert_eq!(
        captured.headers.get("authorization").unwrap(),
        "Bearer private-fixture-key"
    );
    let mut c = blinko_infra::ai::catalog::load(&r.pool)
        .await
        .unwrap()
        .definition;
    let provider_id = c.providers[0].id;
    c.providers[0].base_url = second.base_url.clone();
    c.models[0].model = "new-selected-model".into();
    blinko_infra::ai::catalog::save(
        &r.pool,
        c.revision,
        c,
        std::collections::HashMap::from([(provider_id, Some("new-fixture-key".into()))]),
    )
    .await
    .unwrap();
    assert!(
        String::from_utf8_lossy(&body.collect().await.unwrap().to_bytes()).contains("event: done")
    );
    let original = r.get_run(owner, run.id).await.unwrap();
    assert_eq!(original.model, "fixture-model");
    assert_eq!(original.selection.unwrap().model, "fixture-model");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut second.received)
            .await
            .is_err()
    );
    let c = r.get(owner, run.conversation_id).await.unwrap();
    let mut next = r.input(owner, run.id).await.unwrap();
    next.run_id = Uuid::new_v4();
    next.expected_version = c.version;
    let next = r.create_run(owner, c.id, next).await.unwrap();
    let response = app.oneshot(stream_request(next.id)).await.unwrap();
    assert!(
        String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes())
            .contains("event: done")
    );
    let captured = (&mut second.received).await.unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&captured.body).unwrap();
    assert_eq!(payload["model"], "new-selected-model");
    assert_eq!(
        captured.headers.get("authorization").unwrap(),
        "Bearer new-fixture-key"
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn old_pending_run_without_selection_never_starts_provider() {
    let mut upstream = mock_server(
        200,
        "text/event-stream",
        "",
        Duration::ZERO,
        vec![bytes(TEXT), bytes(FINISH), bytes(DONE)],
        false,
    )
    .await;
    let (app, r, owner, run) = setup(&upstream.base_url).await;
    sqlx::query("UPDATE ai_runs SET selection=NULL WHERE id=$1")
        .bind(run.id)
        .execute(&r.pool)
        .await
        .unwrap();
    let response = app.oneshot(stream_request(run.id)).await.unwrap();
    assert!(
        String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes())
            .contains("configuration_changed")
    );
    assert_eq!(
        r.get_run(owner, run.id).await.unwrap().status,
        RunStatus::Failed
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut upstream.received)
            .await
            .is_err()
    );
}
