#[path = "../../../tests/support/agent_http.rs"]
mod model;
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::{
    RequestContext,
    domain::{agent_execution::*, conversations::RunStatus},
};
use blinko_infra::{agent::PostgresAgentRepository, config::AppConfig, postgres::Database};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
struct Fixture {
    app: Router,
    repo: PostgresAgentRepository,
    owner: i64,
    run: AgentRunDetails,
}
async fn fixture(base: &str, tools: Vec<&str>) -> Fixture {
    let mut c = AppConfig::from_env().unwrap();
    c.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&c).await.unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let owner = i64::from(owner);
    sqlx::query("DELETE FROM config WHERE key IN ('p_ai.catalog.v1','p6.ai.provider.v1') AND \"userId\" IS NULL").execute(db.pool()).await.unwrap();
    let config = blinko_infra::ai::config::ProviderConfig {
        enabled: true,
        base_url: base.into(),
        protocol: "openai-compatible".into(),
        api_key: "private-fixture-key".into(),
        model: "fixture-agent".into(),
        timeout_ms: 5000,
    };
    sqlx::query("INSERT INTO config(key,config) VALUES('p6.ai.provider.v1',$1)")
        .bind(serde_json::to_value(config).unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    blinko_infra::ai::catalog::initialize(db.pool())
        .await
        .unwrap();
    let v2 = tools.iter().any(|s| {
        matches!(
            *s,
            "notes.summarize_range" | "notes.stats" | "interaction.ask_user"
        )
    });
    let repo = PostgresAgentRepository::new(db.pool().clone());
    let conversation = repo.create_conversation(owner, "".into()).await.unwrap();
    let run = repo
        .create_run(
            owner,
            conversation.id,
            CreateAgentRunInput {
                capabilities_version: v2.then_some(2),
                timezone: v2.then(|| "UTC".into()),
                run_id: Uuid::new_v4(),
                text: "fixture request".into(),
                expected_version: 0,
                model_id: None,
                parameters: Default::default(),
                tools: AgentToolSelection {
                    builtin: tools.into_iter().map(String::from).collect(),
                    remote: vec![],
                },
            },
        )
        .await
        .unwrap();
    let app =
        blinko_native::agent::router(blinko_native::DatabaseHandle::Postgres(db.pool().clone()))
            .layer(Extension(RequestContext::authenticated(
                Uuid::new_v4(),
                owner,
                "user",
            )));
    Fixture {
        app,
        repo,
        owner,
        run,
    }
}
fn request(method: &str, path: &str, value: Option<Value>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(
            value
                .map(|v| Body::from(v.to_string()))
                .unwrap_or_else(Body::empty),
        )
        .unwrap()
}
fn stream_path(f: &Fixture) -> String {
    format!("/api/v2/ai/agent/runs/{}/stream", f.run.run.id)
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn actual_stream_reads_then_answers_and_persists() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_search",
            json!({"query":"fixture"}),
        )]),
        model::answer("Final answer"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.search"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let wire = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("event: tool_result"));
    assert!(wire.contains("Final answer"));
    assert!(wire.contains("event: done"));
    assert_eq!(
        f.repo
            .get_run(f.owner, f.run.run.id)
            .await
            .unwrap()
            .run
            .status,
        RunStatus::Completed
    );
    let requests = model.state.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["max_tokens"], 2048);
    assert_eq!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap()["reasoning_content"],
        "fixture reasoning"
    );
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool")
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn confirmed_write_commits_once_and_decision_cannot_change_arguments() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_create",
            json!({"content":"approved body"}),
        )]),
        model::answer("Saved"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut wire = String::new();
    let step = loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(data) = frame.data_ref() {
            wire.push_str(std::str::from_utf8(data).unwrap());
        }
        if let Some(frame) = wire
            .split("\n\n")
            .find(|x| x.starts_with("event: approval_required\n"))
        {
            break serde_json::from_str::<Value>(
                frame
                    .lines()
                    .find_map(|s| s.strip_prefix("data: "))
                    .unwrap(),
            )
            .unwrap();
        }
    };
    assert!(step["approval_expires_at"].is_string());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(&f.repo.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let path = format!(
        "/api/v2/ai/agent/steps/{}/decision",
        step["id"].as_str().unwrap()
    );
    let bad=f.app.clone().oneshot(request("POST",&path,Some(json!({"expected_version":step["version"],"decision":"approve","arguments":{"content":"changed"}})))).await.unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let good = f
        .app
        .clone()
        .oneshot(request(
            "POST",
            &path,
            Some(json!({"expected_version":step["version"],"decision":"approve"})),
        ))
        .await
        .unwrap();
    assert_eq!(good.status(), StatusCode::OK);
    let duplicate = f
        .app
        .clone()
        .oneshot(request(
            "POST",
            &path,
            Some(json!({"expected_version":step["version"],"decision":"approve"})),
        ))
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    while let Some(frame) = body.frame().await {
        let frame = frame.unwrap();
        if let Some(data) = frame.data_ref() {
            wire.push_str(std::str::from_utf8(data).unwrap());
        }
    }
    assert!(wire.contains("Saved"));
    let contents: Vec<String> =
        sqlx::query_scalar("SELECT content FROM notes WHERE \"accountId\"=$1")
            .bind(f.owner)
            .fetch_all(&f.repo.pool)
            .await
            .unwrap();
    assert_eq!(contents, vec!["approved body"]);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn invalid_second_call_has_zero_note_effects() {
    let model = model::server(vec![model::tools_reply(vec![
        model::call(0, "notes_create", json!({"content":"must not save"})),
        model::call(1, "unknown", json!({})),
    ])])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let wire = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("event: error"));
    assert!(!wire.contains("event: approval_required"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(&f.repo.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        f.repo
            .get_run(f.owner, f.run.run.id)
            .await
            .unwrap()
            .run
            .status,
        RunStatus::Failed
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn model_change_before_claim_has_zero_model_io() {
    let model = model::server(vec![model::answer("must not run")]).await;
    let f = fixture(&model.base_url, vec!["notes.search"]).await;
    sqlx::query("UPDATE config SET config=jsonb_set(config::jsonb,'{definition,revision}',to_jsonb((config::jsonb->'definition'->>'revision')::bigint+1)) WHERE key='p_ai.catalog.v1'").execute(&f.repo.pool).await.unwrap();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let wire = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("event: error"));
    assert_eq!(model.state.requests.lock().await.len(), 0);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn anonymous_and_foreign_agent_routes_are_rejected() {
    let model = model::server(vec![]).await;
    let f = fixture(&model.base_url, vec!["notes.search"]).await;
    let anonymous =
        blinko_native::agent::router(blinko_native::DatabaseHandle::Postgres(f.repo.pool.clone()))
            .layer(Extension(RequestContext::anonymous(Uuid::new_v4())));
    assert_eq!(
        anonymous
            .oneshot(request("GET", "/api/v2/ai/agent/conversations", None))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let foreign =
        blinko_native::agent::router(blinko_native::DatabaseHandle::Postgres(f.repo.pool.clone()))
            .layer(Extension(RequestContext::authenticated(
                Uuid::new_v4(),
                f.owner + 100000,
                "user",
            )));
    assert_eq!(
        foreign
            .oneshot(request("POST", &stream_path(&f), None))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

async fn wait_approval(body: &mut Body) -> Value {
    let mut wire = String::new();
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(bytes) = frame.data_ref() {
            wire.push_str(std::str::from_utf8(bytes).unwrap());
        }
        if let Some(frame) = wire
            .split("\n\n")
            .find(|x| x.starts_with("event: approval_required\n"))
        {
            return serde_json::from_str(
                frame
                    .lines()
                    .find_map(|x| x.strip_prefix("data: "))
                    .unwrap(),
            )
            .unwrap();
        }
    }
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn stop_while_awaiting_approval_has_zero_writes_or_continuations() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_create",
            json!({"content":"must not write"}),
        )]),
        model::answer("must not continue"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    wait_approval(&mut body).await;
    let response = f
        .app
        .clone()
        .oneshot(request(
            "POST",
            &format!("/api/v2/ai/agent/runs/{}/cancel", f.run.run.id),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let rest = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(rest.contains("\"status\":\"cancelled\""));
    assert_eq!(model.state.requests.lock().await.len(), 1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(&f.repo.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn model_snapshot_remains_fixed_through_write_approval() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_create",
            json!({"content":"snapshot write"}),
        )]),
        model::answer("Original provider"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let step = wait_approval(&mut body).await;
    let mut saved: Value =
        sqlx::query_scalar("SELECT config FROM config WHERE key='p_ai.catalog.v1'")
            .fetch_one(&f.repo.pool)
            .await
            .unwrap();
    saved["definition"]["revision"] = json!(saved["definition"]["revision"].as_i64().unwrap() + 1);
    saved["definition"]["providers"][0]["base_url"] = json!("http://127.0.0.1:9/v1");
    saved["definition"]["models"][0]["model"] = json!("replacement-model");
    for value in saved["credentials"].as_object_mut().unwrap().values_mut() {
        *value = json!("replacement-key");
    }
    sqlx::query("UPDATE config SET config=$1 WHERE key='p_ai.catalog.v1'")
        .bind(saved)
        .execute(&f.repo.pool)
        .await
        .unwrap();
    let path = format!(
        "/api/v2/ai/agent/steps/{}/decision",
        step["id"].as_str().unwrap()
    );
    assert_eq!(
        f.app
            .clone()
            .oneshot(request(
                "POST",
                &path,
                Some(json!({"expected_version":step["version"],"decision":"approve"}))
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let rest = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(rest.contains("Original provider"));
    assert!(
        model
            .state
            .requests
            .lock()
            .await
            .iter()
            .all(|v| v["model"] == "fixture-agent")
    );
    assert_eq!(model.state.requests.lock().await.len(), 2);
    assert!(
        model
            .state
            .authorization
            .lock()
            .await
            .iter()
            .all(|v| v == "Bearer private-fixture-key")
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn lost_stream_after_committed_write_preserves_one_receipt() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_create",
            json!({"content":"durable write"}),
        )]),
        model::answer("unused after disconnect"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let step = wait_approval(&mut body).await;
    let path = format!(
        "/api/v2/ai/agent/steps/{}/decision",
        step["id"].as_str().unwrap()
    );
    f.app
        .clone()
        .oneshot(request(
            "POST",
            &path,
            Some(json!({"expected_version":step["version"],"decision":"approve"})),
        ))
        .await
        .unwrap();
    let mut wire = String::new();
    loop {
        let frame = body.frame().await.unwrap().unwrap();
        if let Some(bytes) = frame.data_ref() {
            wire.push_str(std::str::from_utf8(bytes).unwrap());
        }
        if wire.contains("event: tool_result") {
            break;
        }
    }
    drop(body);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if f.repo
                .get_run(f.owner, f.run.run.id)
                .await
                .unwrap()
                .run
                .status
                != RunStatus::Running
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let steps = f.repo.steps(f.owner, f.run.run.id).await.unwrap();
    assert_eq!(steps[0].state, AgentStepState::Succeeded);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(&f.repo.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(model.state.requests.lock().await.len(), 1);
    assert_eq!(
        f.app
            .clone()
            .oneshot(request("POST", &stream_path(&f), None))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
}
#[path = "../../../tests/support/ai_http.rs"]
#[allow(dead_code)]
mod held_model;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn locked_checkpoint_stops_actual_upstream_socket() {
    let mut upstream = held_model::mock_server(
        200,
        "text/event-stream",
        "",
        std::time::Duration::ZERO,
        vec![(
            std::time::Duration::ZERO,
            b"data: {\"choices\":[{\"delta\":{\"content\":\"held text\"}}]}\n\n".to_vec(),
        )],
        true,
    )
    .await;
    let f = fixture(&upstream.base_url, vec!["notes.search"]).await;
    let mut blocker = f.repo.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM ai_messages WHERE id=$1 FOR UPDATE")
        .bind(f.run.run.assistant_message_id)
        .execute(&mut *blocker)
        .await
        .unwrap();
    let start = tokio::time::Instant::now();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let wire = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("event: error"));
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            &mut upstream.disconnected
        )
        .await
        .unwrap()
        .unwrap()
    );
    blocker.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn denial_is_a_real_error_and_same_proposal_cannot_return() {
    let args = json!({"content":"denied body"});
    let mut repeated = model::call(0, "notes_create", args.clone());
    repeated["id"] = json!("different-call-id");
    let model = model::server(vec![
        model::tools_reply(vec![model::call(0, "notes_create", args)]),
        model::tools_reply(vec![repeated]),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let step = wait_approval(&mut body).await;
    let path = format!(
        "/api/v2/ai/agent/steps/{}/decision",
        step["id"].as_str().unwrap()
    );
    assert_eq!(
        f.app
            .clone()
            .oneshot(request(
                "POST",
                &path,
                Some(json!({"expected_version":step["version"],"decision":"deny"}))
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let rest = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(rest.contains("User declined"));
    assert!(!rest.contains("event: approval_required"));
    assert!(rest.contains("event: error"));
    assert_eq!(model.state.requests.lock().await.len(), 2);
    let notes: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(&f.repo.pool)
        .await
        .unwrap();
    assert_eq!(notes, 0);
    assert_eq!(f.repo.steps(f.owner, f.run.run.id).await.unwrap().len(), 1);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn expired_approval_stops_without_waiting_or_writing() {
    let model = model::server(vec![model::tools_reply(vec![model::call(
        0,
        "notes_create",
        json!({"content":"expired body"}),
    )])])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let mut wire = String::new();
    loop {
        let frame = body.frame().await.unwrap().unwrap();
        if let Some(bytes) = frame.data_ref() {
            wire.push_str(std::str::from_utf8(bytes).unwrap());
        }
        if wire.contains("event: tool_proposed") {
            break;
        }
    }
    sqlx::query("UPDATE ai_agent_steps SET approval_expires_at=clock_timestamp()-interval '1 second' WHERE run_id=$1").bind(f.run.run.id).execute(&f.repo.pool).await.unwrap();
    let rest = tokio::time::timeout(std::time::Duration::from_secs(3), body.collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    let rest = String::from_utf8(rest.to_vec()).unwrap();
    assert!(rest.contains("approval_expired"));
    assert_eq!(model.state.requests.lock().await.len(), 1);
    let notes: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(&f.repo.pool)
        .await
        .unwrap();
    assert_eq!(notes, 0);
}

#[path = "../../../tests/support/agent_mcp_mock.rs"]
mod remote_mock;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn pinned_model_and_changed_mcp_authorization_are_independent() {
    use blinko_core::ports::conversations::ConversationRepository;
    use blinko_infra::mcp::{client::Policy, repository::Repository};
    let model = model::server(vec![
        model::tools_reply(vec![model::call(0, "remote_0", json!({"text":"request"}))]),
        model::answer("Pinned model explained stale MCP"),
    ])
    .await;
    let mut f = fixture(&model.base_url, vec!["notes.search"]).await;
    f.repo
        .conversations
        .cancel(f.owner, f.run.run.id)
        .await
        .unwrap();
    let remote = remote_mock::server().await;
    let server = Repository {
        pool: f.repo.pool.clone(),
    }
    .save(
        f.owner,
        None,
        "remote".into(),
        remote.url.clone(),
        Some(remote_mock::TOKEN.into()),
        true,
    )
    .await
    .unwrap();
    f.app = blinko_native::agent::router_with_policy(
        blinko_native::DatabaseHandle::Postgres(f.repo.pool.clone()),
        Policy {
            allowed_origins: vec![remote.origin.clone()],
        },
    )
    .layer(Extension(RequestContext::authenticated(
        Uuid::new_v4(),
        f.owner,
        "user",
    )));
    let directory = f
        .app
        .clone()
        .oneshot(request(
            "POST",
            &format!("/api/v2/ai/agent/servers/{}/tools", server.id),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(directory.status(), StatusCode::OK);
    let directory: Value =
        serde_json::from_slice(&directory.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let read = directory
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "read")
        .unwrap();
    f.run = f
        .repo
        .create_run(
            f.owner,
            f.run.run.conversation_id,
            CreateAgentRunInput {
                capabilities_version: None,
                timezone: None,
                run_id: Uuid::new_v4(),
                text: "remote call".into(),
                expected_version: 1,
                model_id: None,
                parameters: Default::default(),
                tools: AgentToolSelection {
                    builtin: vec![],
                    remote: vec![AgentRemoteToolRef {
                        server_id: server.id,
                        revision: 1,
                        name: "read".into(),
                        fingerprint: read["source"]["fingerprint"].as_str().unwrap().into(),
                    }],
                },
            },
        )
        .await
        .unwrap();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let step = wait_approval(&mut body).await;
    sqlx::query("UPDATE config SET config=jsonb_set(config::jsonb,'{definition,revision}',to_jsonb((config::jsonb->'definition'->>'revision')::bigint+1)) WHERE key='p_ai.catalog.v1'").execute(&f.repo.pool).await.unwrap();
    Repository {
        pool: f.repo.pool.clone(),
    }
    .save(
        f.owner,
        Some(server.id),
        "remote".into(),
        remote.url.clone(),
        Some("changed-key".into()),
        true,
    )
    .await
    .unwrap();
    let path = format!(
        "/api/v2/ai/agent/steps/{}/decision",
        step["id"].as_str().unwrap()
    );
    assert_eq!(
        f.app
            .clone()
            .oneshot(request(
                "POST",
                &path,
                Some(json!({"expected_version":step["version"],"decision":"approve"}))
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let rest = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(rest.contains("Pinned model explained stale MCP"));
    assert_eq!(
        remote.state.calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(model.state.requests.lock().await.len(), 2);
    assert_eq!(
        f.repo.steps(f.owner, f.run.run.id).await.unwrap()[0].state,
        AgentStepState::Failed
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn approval_polling_renews_the_run_lease() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_create",
            json!({"content":"renewed approval"}),
        )]),
        model::answer("confirmed after heartbeat"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.create"]).await;
    let mut body = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap()
        .into_body();
    let step = wait_approval(&mut body).await;
    sqlx::query("UPDATE ai_runs SET expires_at=clock_timestamp()+interval '1 second' WHERE id=$1")
        .bind(f.run.run.id)
        .execute(&f.repo.pool)
        .await
        .unwrap();
    let drain = tokio::spawn(async move { body.collect().await.unwrap().to_bytes() });
    tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
    let observed = f.repo.get_run(f.owner, f.run.run.id).await.unwrap();
    assert_eq!(
        observed.run.status,
        RunStatus::Running,
        "approval polling must retain its heartbeat across short operations"
    );
    let response = f
        .app
        .clone()
        .oneshot(request(
            "POST",
            &format!(
                "/api/v2/ai/agent/steps/{}/decision",
                step["id"].as_str().unwrap()
            ),
            Some(json!({"expected_version":step["version"],"decision":"approve"})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let rest = tokio::time::timeout(std::time::Duration::from_secs(5), drain)
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&rest).contains("\"status\":\"completed\""));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(&f.repo.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn fast_model_fragments_renew_lease_and_still_release_io_on_cancel() {
    let model = model::paced_server().await;
    let f = fixture(&model.base_url, vec!["notes.search"]).await;
    let mut body = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap()
        .into_body();
    let mut prefix = String::new();
    while !prefix.contains("event: delta\n") {
        let frame = body.frame().await.unwrap().unwrap();
        if let Ok(bytes) = frame.into_data() {
            prefix.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    sqlx::query("UPDATE ai_runs SET expires_at=clock_timestamp()+interval '1 second' WHERE id=$1")
        .bind(f.run.run.id)
        .execute(&f.repo.pool)
        .await
        .unwrap();
    let drain = tokio::spawn(async move { body.collect().await.unwrap().to_bytes() });
    tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
    assert_eq!(
        f.repo
            .get_run(f.owner, f.run.run.id)
            .await
            .unwrap()
            .run
            .status,
        RunStatus::Running,
        "fragments faster than the heartbeat period must not starve lease renewal"
    );
    let response = f
        .app
        .clone()
        .oneshot(request(
            "POST",
            &format!("/api/v2/ai/agent/runs/{}/cancel", f.run.run.id),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let rest = tokio::time::timeout(std::time::Duration::from_secs(2), drain)
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&rest).contains("\"status\":\"cancelled\""));
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !model.state.closed.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn v2_range_overflow_never_sends_a_second_paid_request() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_summarize_range",
            json!({"date_from":"2024-01-01","date_to":"2024-12-31","timezone":"UTC"}),
        )]),
        model::answer("Must not run"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.summarize_range"]).await;
    sqlx::query("INSERT INTO notes(\"accountId\",content,\"createdAt\") SELECT $1,'tiny','2024-06-01T12:00:00Z'::timestamptz FROM generate_series(1,1001)").bind(f.owner as i32).execute(&f.repo.pool).await.unwrap();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let wire = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("range_too_large"), "{wire}");
    assert!(!wire.contains("Must not run"));
    assert_eq!(model.state.requests.lock().await.len(), 1);
    assert_eq!(
        f.repo
            .get_run(f.owner, f.run.run.id)
            .await
            .unwrap()
            .run
            .status,
        RunStatus::Failed
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn v2_question_accepts_answer_then_continues_without_approving_writes() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "interaction_ask_user",
            json!({"question":"哪一年？","options":["2024","2025"]}),
        )]),
        model::answer("收到2024"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["interaction.ask_user"]).await;
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let mut wire = String::new();
    let step = loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame())
            .await
            .unwrap()
            .expect("question stream ended")
            .unwrap();
        if let Ok(bytes) = frame.into_data() {
            wire.push_str(std::str::from_utf8(&bytes).unwrap());
        }
        if wire.contains("event: question_required") {
            break f.repo.steps(f.owner, f.run.run.id).await.unwrap().remove(0);
        }
    };
    let schema: Value = serde_json::from_str(blinko_contract::OPENAPI_JSON).unwrap();
    let waiting =
        serde_json::to_value(f.repo.get_run(f.owner, f.run.run.id).await.unwrap()).unwrap();
    assert!(
        schema["components"]["schemas"]["AgentRunDetails"]["properties"]["phase"]["enum"]
            .as_array()
            .unwrap()
            .contains(&waiting["phase"])
    );
    let discovery = f
        .app
        .clone()
        .oneshot(request(
            "GET",
            "/api/v2/ai/agent/tools?capabilities_version=2",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(discovery.status(), StatusCode::OK);
    let discovery: Value =
        serde_json::from_slice(&discovery.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(discovery["builtin"].as_array().unwrap().len(), 7);
    assert!(discovery["builtin"].as_array().unwrap().len() as u64 <= schema["components"]["schemas"]["AgentToolsResponse"]["properties"]["builtin"]["maxItems"].as_u64().unwrap());
    let path = format!("/api/v2/ai/agent/steps/{}/answer", step.id);
    let response=f.app.clone().oneshot(request("POST",&path,Some(json!({"request_id":Uuid::new_v4(),"expected_version":step.version,"answer":"2024"})))).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    wire.push_str(std::str::from_utf8(&body.collect().await.unwrap().to_bytes()).unwrap());
    assert!(wire.contains("收到2024"));
    assert!(!wire.contains("event: approval_required"));
    let requests = model.state.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert!(requests[1]["messages"].to_string().contains("2024"));
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn complete_material_that_exceeds_model_budget_is_not_sent_or_marked_complete() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_summarize_range",
            json!({"date_from":"2024-01-01","date_to":"2024-12-31","timezone":"UTC"}),
        )]),
        model::answer("Must not see oversized context"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.summarize_range"]).await;
    sqlx::query("INSERT INTO notes(\"accountId\",content,\"createdAt\") VALUES($1,$2,'2024-06-01T12:00:00Z'::timestamptz)").bind(f.owner as i32).bind("x".repeat(43000)).execute(&f.repo.pool).await.unwrap();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let wire = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("range_too_large"));
    assert_eq!(model.state.requests.lock().await.len(), 1);
    let steps = f.repo.steps(f.owner, f.run.run.id).await.unwrap();
    let result: Value = serde_json::from_str(&steps[0].result.as_ref().unwrap().content).unwrap();
    assert_eq!(result["complete"], false);
    assert_eq!(result["included_count"], 0);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn revoking_a_source_after_tool_result_stops_current_memory_and_hides_history() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_summarize_range",
            json!({"date_from":"2024-01-01","date_to":"2024-12-31","timezone":"UTC"}),
        )]),
        model::answer("Must not see revoked source"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.summarize_range"]).await;
    let note:i32=sqlx::query_scalar("INSERT INTO notes(\"accountId\",content,\"createdAt\") VALUES($1,'private range material','2024-06-01T12:00:00Z'::timestamptz) RETURNING id").bind(f.owner as i32).fetch_one(&f.repo.pool).await.unwrap();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let mut wire = String::new();
    loop {
        let frame = body.frame().await.unwrap().unwrap();
        if let Some(bytes) = frame.data_ref() {
            wire.push_str(std::str::from_utf8(bytes).unwrap());
        }
        if wire.contains("event: tool_result") {
            break;
        }
    }
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(note)
        .execute(&f.repo.pool)
        .await
        .unwrap();
    let rest = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(rest.contains("source_unavailable"));
    assert_eq!(model.state.requests.lock().await.len(), 1);
    let steps = f.repo.steps(f.owner, f.run.run.id).await.unwrap();
    assert!(
        !steps[0]
            .result
            .as_ref()
            .unwrap()
            .content
            .contains("private range material")
    );
    let page = f
        .repo
        .messages(f.owner, f.run.run.conversation_id, None, 100)
        .await
        .unwrap();
    assert!(
        !page
            .items
            .iter()
            .any(|m| m.content.contains("private range material"))
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn revoking_a_source_during_pending_provider_stops_before_new_output() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_summarize_range",
            json!({"date_from":"2024-01-01","date_to":"2024-12-31","timezone":"UTC"}),
        )]),
        model::answer("Must not see revoked source"),
    ])
    .await;
    model
        .state
        .pause_second
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let f = fixture(&model.base_url, vec!["notes.summarize_range"]).await;
    let note:i32=sqlx::query_scalar("INSERT INTO notes(\"accountId\",content,\"createdAt\") VALUES($1,'private range material','2024-06-01T12:00:00Z'::timestamptz) RETURNING id").bind(f.owner as i32).fetch_one(&f.repo.pool).await.unwrap();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let reader =
        tokio::spawn(async move { response.into_body().collect().await.unwrap().to_bytes() });
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        model.state.second_started.notified(),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(note)
        .execute(&f.repo.pool)
        .await
        .unwrap();
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(2), reader)
        .await
        .expect("revocation must stop pending provider IO")
        .unwrap();
    let rest = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(rest.contains("source_unavailable"));
    assert!(!rest.contains("Must not see revoked source"));
    assert_eq!(model.state.requests.lock().await.len(), 2);
    let steps = f.repo.steps(f.owner, f.run.run.id).await.unwrap();
    assert!(
        !steps[0]
            .result
            .as_ref()
            .unwrap()
            .content
            .contains("private range material")
    );
    let page = f
        .repo
        .messages(f.owner, f.run.run.conversation_id, None, 100)
        .await
        .unwrap();
    assert!(
        !page
            .items
            .iter()
            .any(|m| m.content.contains("private range material"))
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn omitted_history_does_not_inherit_sources_or_block_a_small_complete_summary() {
    let model = model::server(vec![
        model::tools_reply(vec![model::call(
            0,
            "notes_summarize_range",
            json!({"date_from":"2024-01-01","date_to":"2024-12-31","timezone":"UTC"}),
        )]),
        model::answer("Small complete summary"),
    ])
    .await;
    let f = fixture(&model.base_url, vec!["notes.summarize_range"]).await;
    let previous = Uuid::new_v4();
    let user = Uuid::new_v4();
    let assistant = Uuid::new_v4();
    sqlx::query("INSERT INTO ai_runs(id,conversation_id,account_id,input,status,user_message_id,assistant_message_id) VALUES($1,$2,$3,'{}','completed',$4,$5)").bind(previous).bind(f.run.run.conversation_id).bind(f.owner as i32).bind(user).bind(assistant).execute(&f.repo.pool).await.unwrap();
    sqlx::query("INSERT INTO ai_messages(id,conversation_id,sequence,role,content,run_id,status) VALUES($1,$2,-2,'user','old question',$3,'completed'),($4,$2,-1,'assistant','old answer',$3,'completed')").bind(user).bind(f.run.run.conversation_id).bind(previous).bind(assistant).execute(&f.repo.pool).await.unwrap();
    sqlx::query("INSERT INTO ai_agent_runs(run_id,tools) VALUES($1,$2)")
        .bind(previous)
        .bind(serde_json::to_value(&f.run.tools).unwrap())
        .execute(&f.repo.pool)
        .await
        .unwrap();
    let old = blinko_core::domain::agent::AgentRound {
        content: format!("OMITTED_HISTORY_MARKER{}", "x".repeat(42000)),
        reasoning: String::new(),
        calls: vec![],
        finish_reason: blinko_core::domain::agent::AgentFinishReason::Stop,
        usage: Default::default(),
    };
    sqlx::query("INSERT INTO ai_agent_rounds(run_id,round,response) VALUES($1,1,$2)")
        .bind(previous)
        .bind(serde_json::to_value(old).unwrap())
        .execute(&f.repo.pool)
        .await
        .unwrap();
    let source: i32 = sqlx::query_scalar("INSERT INTO notes(\"accountId\",content,\"createdAt\") VALUES($1,'old only source','2020-01-01Z'::timestamptz) RETURNING id").bind(f.owner as i32).fetch_one(&f.repo.pool).await.unwrap();
    sqlx::query("INSERT INTO ai_agent_insight_sources(run_id,note_id,revision) SELECT $1,id,revision FROM notes WHERE id=$2").bind(previous).bind(source).execute(&f.repo.pool).await.unwrap();
    sqlx::query("INSERT INTO notes(\"accountId\",content,\"createdAt\") VALUES($1,'small material','2024-06-01Z'::timestamptz)").bind(f.owner as i32).execute(&f.repo.pool).await.unwrap();
    let response = f
        .app
        .clone()
        .oneshot(request("POST", &stream_path(&f), None))
        .await
        .unwrap();
    let mut body = response.into_body();
    let mut wire = String::new();
    loop {
        let Some(frame) = body.frame().await else {
            break;
        };
        if let Some(bytes) = frame.unwrap().data_ref() {
            wire.push_str(std::str::from_utf8(bytes).unwrap());
        }
        if wire.contains("event: tool_result") {
            break;
        }
    }
    assert!(
        !model.state.requests.lock().await[0]
            .to_string()
            .contains("OMITTED_HISTORY_MARKER")
    );
    let inherited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ai_agent_insight_sources WHERE run_id=$1 AND note_id=$2",
    )
    .bind(f.run.run.id)
    .bind(source)
    .fetch_one(&f.repo.pool)
    .await
    .unwrap();
    assert_eq!(
        inherited, 0,
        "history omitted from model must not acquire provenance"
    );
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(source)
        .execute(&f.repo.pool)
        .await
        .unwrap();
    wire.push_str(std::str::from_utf8(&body.collect().await.unwrap().to_bytes()).unwrap());
    assert!(wire.contains("Small complete summary"), "{wire}");
    assert!(!wire.contains("range_too_large"));
    assert_eq!(model.state.requests.lock().await.len(), 2);
}
