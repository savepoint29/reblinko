#[path = "../../../tests/support/agent_mcp_mock.rs"]
mod mock;
use blinko_core::{
    ActorContext,
    domain::{agent::*, agent_execution::*, conversations::RunLease},
    ports::conversations::ConversationRepository,
};
use blinko_infra::{
    agent::{AgentRemoteTools, PostgresAgentRepository},
    config::AppConfig,
    mcp::{client::Policy, repository::Repository},
    postgres::Database,
};
use std::sync::atomic::Ordering;
use uuid::Uuid;
struct Fixture {
    db: Database,
    owner: i64,
    server_id: i64,
    mock: mock::McpMock,
    remote: AgentRemoteTools,
    repo: PostgresAgentRepository,
}
async fn fixture() -> Fixture {
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    sqlx::query("DELETE FROM config WHERE key IN ('p_ai.catalog.v1','p6.ai.provider.v1') AND \"userId\" IS NULL").execute(db.pool()).await.unwrap();
    let saved = blinko_infra::ai::config::ProviderConfig {
        enabled: true,
        protocol: "openai-compatible".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "test-agent".into(),
        api_key: "fixture-only".into(),
        timeout_ms: 5000,
    };
    sqlx::query("INSERT INTO config(key,config) VALUES('p6.ai.provider.v1',$1)")
        .bind(serde_json::to_value(saved).unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    blinko_infra::ai::catalog::initialize(db.pool())
        .await
        .unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let owner = i64::from(owner);
    let mock = mock::server().await;
    let repository = Repository {
        pool: db.pool().clone(),
    };
    let server = repository
        .save(
            owner,
            None,
            "fixture".into(),
            mock.url.clone(),
            Some(mock::TOKEN.into()),
            true,
        )
        .await
        .unwrap();
    let remote = AgentRemoteTools::new(
        db.pool().clone(),
        Policy {
            allowed_origins: vec![mock.origin.clone()],
        },
    );
    let repo = PostgresAgentRepository::new(db.pool().clone());
    Fixture {
        db,
        owner,
        server_id: server.id,
        mock,
        remote,
        repo,
    }
}
fn actor(f: &Fixture) -> ActorContext {
    ActorContext {
        account_id: f.owner,
        role: "user".into(),
    }
}
async fn proposal(f: &Fixture) -> (RunLease, AgentStep) {
    let discovered = f.remote.discover(f.owner, f.server_id).await.unwrap();
    let read = discovered.into_iter().find(|d| d.name == "read").unwrap();
    let fingerprint = match read.source {
        ToolSource::Remote { fingerprint, .. } => fingerprint,
        _ => panic!("not remote"),
    };
    let c = f
        .repo
        .create_conversation(f.owner, "".into())
        .await
        .unwrap();
    let run = f
        .repo
        .create_run(
            f.owner,
            c.id,
            CreateAgentRunInput {
                capabilities_version: None,
                timezone: None,
                run_id: Uuid::new_v4(),
                text: "hello".into(),
                expected_version: 0,
                model_id: None,
                parameters: Default::default(),
                tools: AgentToolSelection {
                    builtin: vec![],
                    remote: vec![AgentRemoteToolRef {
                        server_id: f.server_id,
                        revision: 1,
                        name: read.name,
                        fingerprint,
                    }],
                },
            },
        )
        .await
        .unwrap();
    let definition = run.tools[0].clone();
    let call = AgentToolCall {
        id: "a".into(),
        name: definition.alias.clone(),
        arguments: serde_json::json!({"text":"fixture marker"}),
    };
    let prepared = f
        .remote
        .prepare_call(&actor(f), &definition, &call)
        .await
        .unwrap();
    let lease = f
        .repo
        .conversations
        .claim(f.owner, run.run.id)
        .await
        .unwrap();
    let index = f.repo.begin_model_round(&lease).await.unwrap();
    let response = AgentRound {
        content: String::new(),
        reasoning: String::new(),
        calls: vec![call],
        finish_reason: AgentFinishReason::ToolCalls,
        usage: Default::default(),
    };
    let step = f
        .repo
        .record_round(&lease, index, response, vec![prepared])
        .await
        .unwrap()
        .remove(0);
    (lease, step)
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn discovery_is_bound_filtered_and_redacted() {
    let f = fixture().await;
    let tools = f.remote.discover(f.owner, f.server_id).await.unwrap();
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().all(|d| d.effect == ToolEffect::ConfirmRemote));
    assert!(tools.iter().all(|d| d.name != "destroy"));
    let public = serde_json::to_string(&tools).unwrap();
    assert!(!public.contains("agent-private"));
    f.mock.state.echo_metadata.store(true, Ordering::SeqCst);
    assert!(f.remote.discover(f.owner, f.server_id).await.is_err());
    assert!(
        f.remote
            .discover(f.owner + 100000, f.server_id)
            .await
            .is_err()
    );
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn approval_and_revision_changes_prevent_dispatch() {
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    assert!(f.remote.execute(&actor(&f), &lease, &step).await.is_err());
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 0);
    let approved = f
        .repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    Repository {
        pool: f.db.pool().clone(),
    }
    .save(
        f.owner,
        Some(f.server_id),
        "changed".into(),
        f.mock.url.clone(),
        Some("changed-token".into()),
        true,
    )
    .await
    .unwrap();
    let failed = f
        .remote
        .execute(&actor(&f), &lease, &approved)
        .await
        .unwrap();
    assert_eq!(failed.state, AgentStepState::Failed);
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn changed_remote_schema_invalidates_old_approval() {
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    let approved = f
        .repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    f.mock.state.revision.fetch_add(1, Ordering::SeqCst);
    let failed = f
        .remote
        .execute(&actor(&f), &lease, &approved)
        .await
        .unwrap();
    assert_eq!(failed.state, AgentStepState::Failed);
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn known_remote_call_dispatches_once_and_redacts_result() {
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    let approved = f
        .repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    let first = f
        .remote
        .execute(&actor(&f), &lease, &approved)
        .await
        .unwrap();
    assert_eq!(first.state, AgentStepState::Succeeded);
    let public = serde_json::to_string(&first).unwrap();
    assert!(!public.contains("agent-private"));
    assert!(public.contains("[redacted]"));
    let duplicate = f
        .remote
        .execute(&actor(&f), &lease, &approved)
        .await
        .unwrap();
    assert_eq!(first.result, duplicate.result);
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 1);
    let requests = f.mock.state.requests.lock().await;
    assert_eq!(requests[0]["name"], "read");
    assert_eq!(requests[0]["arguments"]["text"], "fixture marker");
    assert!(
        f.mock
            .state
            .authorization
            .lock()
            .await
            .iter()
            .all(|h| h == &format!("Bearer {}", mock::TOKEN))
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn cancelled_dispatch_is_unknown_and_never_resent() {
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    let approved = f
        .repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    f.mock.state.hang.store(true, Ordering::SeqCst);
    {
        let actor = actor(&f);
        let future = f.remote.execute(&actor, &lease, &approved);
        tokio::pin!(future);
        tokio::select! { result=&mut future=>panic!("unexpected early result: {}",result.is_ok()),_=f.mock.state.called.notified()=>{},_=tokio::time::sleep(std::time::Duration::from_secs(5))=>panic!("tool was not dispatched") }
    }
    f.repo
        .conversations
        .cancel(f.owner, lease.run_id)
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        f.mock.state.closed.notified(),
    )
    .await
    .unwrap();
    assert_eq!(f.mock.state.disconnected.load(Ordering::SeqCst), 1);
    let step = f.repo.steps(f.owner, lease.run_id).await.unwrap().remove(0);
    assert_eq!(step.state, AgentStepState::OutcomeUnknown);
    assert_eq!(
        step.result.as_ref().unwrap().certainty,
        OutcomeCertainty::Unknown
    );
    let duplicate = f
        .remote
        .execute(&actor(&f), &lease, &approved)
        .await
        .unwrap();
    assert_eq!(duplicate.state, AgentStepState::OutcomeUnknown);
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn same_tool_name_two_servers_never_crosses() {
    let f = fixture().await;
    let second = mock::server().await;
    let server = Repository {
        pool: f.db.pool().clone(),
    }
    .save(
        f.owner,
        None,
        "second".into(),
        second.url.clone(),
        Some(mock::TOKEN.into()),
        true,
    )
    .await
    .unwrap();
    let remote = AgentRemoteTools::new(
        f.db.pool().clone(),
        Policy {
            allowed_origins: vec![f.mock.origin.clone(), second.origin.clone()],
        },
    );
    let mut selected = vec![];
    for id in [f.server_id, server.id] {
        let definition = remote
            .discover(f.owner, id)
            .await
            .unwrap()
            .into_iter()
            .find(|d| d.name == "read")
            .unwrap();
        let fingerprint = match definition.source {
            ToolSource::Remote { fingerprint, .. } => fingerprint,
            _ => panic!("not remote"),
        };
        selected.push(AgentRemoteToolRef {
            server_id: id,
            revision: 1,
            name: definition.name,
            fingerprint,
        });
    }
    let c = f
        .repo
        .create_conversation(f.owner, "".into())
        .await
        .unwrap();
    let run = f
        .repo
        .create_run(
            f.owner,
            c.id,
            CreateAgentRunInput {
                capabilities_version: None,
                timezone: None,
                run_id: Uuid::new_v4(),
                text: "hello".into(),
                expected_version: 0,
                model_id: None,
                parameters: Default::default(),
                tools: AgentToolSelection {
                    builtin: vec![],
                    remote: selected,
                },
            },
        )
        .await
        .unwrap();
    let mut prepared = vec![];
    let mut calls = vec![];
    for (index, definition) in run.tools.iter().enumerate() {
        assert_eq!(definition.alias, format!("remote_{index}"));
        let call = AgentToolCall {
            id: format!("c{index}"),
            name: definition.alias.clone(),
            arguments: serde_json::json!({"text":format!("marker{index}")}),
        };
        prepared.push(
            remote
                .prepare_call(&actor(&f), definition, &call)
                .await
                .unwrap(),
        );
        calls.push(call);
    }
    let lease = f
        .repo
        .conversations
        .claim(f.owner, run.run.id)
        .await
        .unwrap();
    let index = f.repo.begin_model_round(&lease).await.unwrap();
    let steps = f
        .repo
        .record_round(
            &lease,
            index,
            AgentRound {
                content: String::new(),
                reasoning: String::new(),
                calls,
                finish_reason: AgentFinishReason::ToolCalls,
                usage: Default::default(),
            },
            prepared,
        )
        .await
        .unwrap();
    for step in steps {
        let approved = f
            .repo
            .decide(f.owner, step.id, step.version, AgentDecision::Approve)
            .await
            .unwrap();
        assert_eq!(
            remote
                .execute(&actor(&f), &lease, &approved)
                .await
                .unwrap()
                .state,
            AgentStepState::Succeeded
        );
    }
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 1);
    assert_eq!(second.state.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.mock.state.requests.lock().await[0]["arguments"]["text"],
        "marker0"
    );
    assert_eq!(
        second.state.requests.lock().await[0]["arguments"]["text"],
        "marker1"
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn credential_bearing_result_keys_fail_without_leaking_or_retrying() {
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    let approved = f
        .repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    f.mock.state.echo_keys.store(true, Ordering::SeqCst);
    let result = f
        .remote
        .execute(&actor(&f), &lease, &approved)
        .await
        .unwrap();
    assert_eq!(result.state, AgentStepState::OutcomeUnknown);
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("agent-private")
    );
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn retry_after_directory_deletion_keeps_original_snapshot() {
    let f = fixture().await;
    let (lease, _) = proposal(&f).await;
    let before = f.repo.get_run(f.owner, lease.run_id).await.unwrap();
    let input = f.repo.input(f.owner, lease.run_id).await.unwrap();
    Repository {
        pool: f.db.pool().clone(),
    }
    .delete(f.owner, f.server_id)
    .await
    .unwrap();
    sqlx::query("DELETE FROM config WHERE key='p_ai.catalog.v1'")
        .execute(f.db.pool())
        .await
        .unwrap();
    let retried = f
        .repo
        .create_run(f.owner, before.run.conversation_id, input.clone())
        .await
        .unwrap();
    assert_eq!(before.tools, retried.tools);
    assert_eq!(before.run.selection, retried.run.selection);
    let mut changed = input;
    changed.tools.remote[0].name = "different".into();
    assert!(matches!(
        f.repo
            .create_run(f.owner, before.run.conversation_id, changed)
            .await,
        Err(blinko_core::AppError::Conflict(_))
    ));
    assert_eq!(f.mock.state.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn historical_remote_results_keep_source_without_callable_aliases() {
    use blinko_core::domain::conversations::{RunOutcome, RunStatus};
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    let approved = f
        .repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    f.remote
        .execute(&actor(&f), &lease, &approved)
        .await
        .unwrap();
    let index = f.repo.begin_model_round(&lease).await.unwrap();
    f.repo
        .record_round(
            &lease,
            index,
            AgentRound {
                content: "Historical answer".into(),
                reasoning: String::new(),
                calls: vec![],
                finish_reason: AgentFinishReason::Stop,
                usage: Default::default(),
            },
            vec![],
        )
        .await
        .unwrap();
    f.repo
        .conversations
        .finish(
            &lease,
            RunOutcome {
                status: RunStatus::Completed,
                error: None,
                usage: None,
                finish_reason: Some("stop".into()),
            },
        )
        .await
        .unwrap();
    let previous = f.repo.get_run(f.owner, lease.run_id).await.unwrap();
    let current = f
        .repo
        .create_run(
            f.owner,
            previous.run.conversation_id,
            CreateAgentRunInput {
                capabilities_version: None,
                timezone: None,
                run_id: Uuid::new_v4(),
                text: "follow up".into(),
                expected_version: 1,
                model_id: None,
                parameters: Default::default(),
                tools: AgentToolSelection {
                    builtin: vec!["notes.search".into()],
                    remote: vec![],
                },
            },
        )
        .await
        .unwrap();
    let (history, _) = f
        .repo
        .history(f.owner, current.run.id, 1048576)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    let mut text = String::new();
    for message in &history[0].messages {
        if let AgentMessage::Assistant { content, calls, .. } = message {
            assert!(
                calls.is_empty(),
                "historical aliases must not acquire a new run's meaning"
            );
            text.push_str(content);
        }
    }
    assert!(text.contains(&format!("\"server_id\":{}", f.server_id)));
    assert!(text.contains("\"name\":\"read\""));
    assert!(text.contains("Historical answer"));
    assert!(!text.contains("agent-private"));
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn stale_selection_cannot_rebind_after_identical_schema_rediscovery() {
    let f = fixture().await;
    let selected = f
        .remote
        .discover(f.owner, f.server_id)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == "read")
        .unwrap();
    let ToolSource::Remote { fingerprint, .. } = selected.source else {
        panic!("remote expected")
    };
    let replacement = mock::server().await;
    let repository = Repository {
        pool: f.db.pool().clone(),
    };
    repository
        .save(
            f.owner,
            Some(f.server_id),
            "replacement destination".into(),
            replacement.url.clone(),
            Some("replacement-fixture-token".into()),
            true,
        )
        .await
        .unwrap();
    let remote = AgentRemoteTools::new(
        f.db.pool().clone(),
        Policy {
            allowed_origins: vec![replacement.origin.clone()],
        },
    );
    let rediscovered = remote.discover(f.owner, f.server_id).await.unwrap();
    let ToolSource::Remote {
        fingerprint: replacement_fingerprint,
        ..
    } = &rediscovered
        .iter()
        .find(|t| t.name == "read")
        .unwrap()
        .source
    else {
        panic!("remote expected")
    };
    assert_eq!(
        &fingerprint, replacement_fingerprint,
        "same schema deliberately retains fingerprint"
    );
    let c = f
        .repo
        .create_conversation(f.owner, "".into())
        .await
        .unwrap();
    let result = f
        .repo
        .create_run(
            f.owner,
            c.id,
            CreateAgentRunInput {
                capabilities_version: None,
                timezone: None,
                run_id: Uuid::new_v4(),
                text: "old selection".into(),
                expected_version: 0,
                model_id: None,
                parameters: Default::default(),
                tools: AgentToolSelection {
                    builtin: vec![],
                    remote: vec![AgentRemoteToolRef {
                        server_id: f.server_id,
                        revision: 1,
                        name: "read".into(),
                        fingerprint,
                    }],
                },
            },
        )
        .await;
    assert!(
        result.is_err(),
        "a prior selection must not silently adopt a new destination/revision just because its schema matches"
    );
    assert_eq!(replacement.state.calls.load(Ordering::SeqCst), 0);
}

// The row is only locked, never changed by the blocker. Time predicates must be
// evaluated again after acquiring the lock, not just before waiting for it.
async fn lock_past_expiry(f: &Fixture, run: Uuid) -> sqlx::Transaction<'_, sqlx::Postgres> {
    sqlx::query(
        "UPDATE ai_runs SET expires_at=clock_timestamp()+interval '180 milliseconds' WHERE id=$1",
    )
    .bind(run)
    .execute(f.db.pool())
    .await
    .unwrap();
    let mut tx = f.db.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM ai_runs WHERE id=$1 FOR UPDATE")
        .bind(run)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx
}
async fn release_after_waiting(mut tx: sqlx::Transaction<'_, sqlx::Postgres>, f: &Fixture) {
    tokio::time::timeout(std::time::Duration::from_millis(120),async{
        loop {
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND pid<>pg_backend_pid())").fetch_one(f.db.pool()).await.unwrap();
            if waiting{break;}
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    sqlx::query("SELECT pg_sleep(0.24)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn approval_rechecks_lease_after_waiting_for_unchanged_run_lock() {
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    let tx = lock_past_expiry(&f, lease.run_id).await;
    let repo = f.repo.clone();
    let owner = f.owner;
    let attempt = tokio::spawn(async move {
        repo.decide(owner, step.id, step.version, AgentDecision::Approve)
            .await
    });
    release_after_waiting(tx, &f).await;
    assert!(
        attempt.await.unwrap().is_err(),
        "approval cannot commit after the run expired during the lock wait"
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn heartbeat_cannot_revive_a_lease_expired_while_waiting_for_run_lock() {
    let f = fixture().await;
    let (lease, _) = proposal(&f).await;
    let tx = lock_past_expiry(&f, lease.run_id).await;
    let repo = f.repo.clone();
    let attempt = tokio::spawn(async move { repo.conversations.heartbeat(&lease).await });
    release_after_waiting(tx, &f).await;
    assert!(
        !attempt.await.unwrap().unwrap(),
        "heartbeat cannot revive a lease after its lock wait crossed expiry"
    );
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn execution_rechecks_lease_after_waiting_for_unchanged_run_lock() {
    let f = fixture().await;
    let (lease, step) = proposal(&f).await;
    let approved = f
        .repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    let tx = lock_past_expiry(&f, lease.run_id).await;
    let repo = f.repo.clone();
    let attempt = tokio::spawn(async move {
        repo.reserve_step(&lease, approved.id, approved.version)
            .await
    });
    release_after_waiting(tx, &f).await;
    assert!(
        attempt.await.unwrap().is_err(),
        "execution cannot reserve an expired lease after the lock wait"
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn old_revisionless_identity_replays_but_cannot_admit_new_work() {
    let f = fixture().await;
    let (lease, _) = proposal(&f).await;
    sqlx::query("UPDATE ai_runs SET input=input #- '{tools,remote,0,revision}' WHERE id=$1")
        .bind(lease.run_id)
        .execute(f.db.pool())
        .await
        .unwrap();
    let input = f.repo.input(f.owner, lease.run_id).await.unwrap();
    assert_eq!(input.tools.remote[0].revision, 0);
    let original = f.repo.get_run(f.owner, lease.run_id).await.unwrap();
    Repository {
        pool: f.db.pool().clone(),
    }
    .delete(f.owner, f.server_id)
    .await
    .unwrap();
    let retry = f
        .repo
        .create_run(f.owner, original.run.conversation_id, input.clone())
        .await
        .unwrap();
    assert_eq!(retry.run.id, lease.run_id);
    let c = f
        .repo
        .create_conversation(f.owner, "".into())
        .await
        .unwrap();
    let mut fresh = input;
    fresh.run_id = Uuid::new_v4();
    assert!(f.repo.create_run(f.owner, c.id, fresh).await.is_err());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_messages WHERE conversation_id=$1")
            .bind(c.id)
            .fetch_one(f.db.pool())
            .await
            .unwrap();
    assert_eq!(
        count, 0,
        "missing revision fails the new admission atomically"
    );
}
