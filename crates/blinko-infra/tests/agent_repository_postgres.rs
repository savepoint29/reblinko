use blinko_core::{AppError, ports::conversations::ConversationRepository};
use blinko_infra::{
    config::AppConfig, conversations::PostgresConversationRepository, postgres::Database,
};
use uuid::Uuid;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn old_text_handlers_do_not_observe_agent_conversations() {
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO ai_conversations(id,account_id,mode,title) VALUES($1,$2,'agent','test')",
    )
    .bind(id)
    .bind(owner)
    .execute(db.pool())
    .await
    .unwrap();
    let text = PostgresConversationRepository::new(db.pool().clone());
    assert!(
        text.list(i64::from(owner), None, 50)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(matches!(
        text.get(i64::from(owner), id).await,
        Err(AppError::NotFound(_))
    ));
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn same_uuid_tools_and_model_identity() {
    use blinko_core::domain::agent_execution::{AgentToolSelection, CreateAgentRunInput};
    use blinko_infra::agent::PostgresAgentRepository;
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
    let repo = PostgresAgentRepository::new(db.pool().clone());
    let conversation = repo
        .create_conversation(i64::from(owner), "".into())
        .await
        .unwrap();
    let input = CreateAgentRunInput {
        capabilities_version: None,
        timezone: None,
        run_id: Uuid::new_v4(),
        text: "hello".into(),
        expected_version: 0,
        model_id: None,
        parameters: Default::default(),
        tools: AgentToolSelection {
            builtin: vec!["notes.search".into()],
            remote: vec![],
        },
    };
    let first = repo
        .create_run(i64::from(owner), conversation.id, input.clone())
        .await
        .unwrap();
    sqlx::query("DELETE FROM config WHERE key='p_ai.catalog.v1'")
        .execute(db.pool())
        .await
        .unwrap();
    let second = repo
        .create_run(i64::from(owner), conversation.id, input.clone())
        .await
        .unwrap();
    assert_eq!(first.run.id, second.run.id);
    assert_eq!(first.run.selection, second.run.selection);
    let mut changed = input;
    changed.tools.builtin = vec!["notes.get".into()];
    assert!(matches!(
        repo.create_run(i64::from(owner), conversation.id, changed)
            .await,
        Err(AppError::Conflict(_))
    ));
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn duplicate_and_late_approval() {
    use blinko_core::{
        domain::{agent::*, agent_execution::*},
        ports::conversations::ConversationRepository,
    };
    use blinko_infra::agent::PostgresAgentRepository;
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let conversation = Uuid::new_v4();
    let run = Uuid::new_v4();
    let user = Uuid::new_v4();
    let assistant = Uuid::new_v4();
    let definition = blinko_core::application::agent::tools::builtin_tool_definitions()
        .into_iter()
        .find(|d| d.name == "notes.create")
        .unwrap();
    sqlx::query("INSERT INTO ai_conversations(id,account_id,mode,title) VALUES($1,$2,'agent','')")
        .bind(conversation)
        .bind(owner)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO ai_runs(id,conversation_id,account_id,input,user_message_id,assistant_message_id) VALUES($1,$2,$3,'{}',$4,$5)").bind(run).bind(conversation).bind(owner).bind(user).bind(assistant).execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO ai_messages(id,conversation_id,sequence,role,run_id,status) VALUES($1,$2,1,'user',$3,'completed'),($4,$2,2,'assistant',$3,'running')").bind(user).bind(conversation).bind(run).bind(assistant).execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO ai_agent_runs(run_id,tools) VALUES($1,$2)")
        .bind(run)
        .bind(serde_json::json!([definition]))
        .execute(db.pool())
        .await
        .unwrap();
    let repo = PostgresAgentRepository::new(db.pool().clone());
    let owner = i64::from(owner);
    let lease = repo.conversations.claim(owner, run).await.unwrap();
    let index = repo.begin_model_round(&lease).await.unwrap();
    let call = AgentToolCall {
        id: "call1".into(),
        name: definition.alias.clone(),
        arguments: serde_json::json!({"content":"hello"}),
    };
    let response = AgentRound {
        content: String::new(),
        reasoning: String::new(),
        calls: vec![call.clone()],
        finish_reason: AgentFinishReason::ToolCalls,
        usage: Default::default(),
    };
    let steps = repo
        .record_round(
            &lease,
            index,
            response,
            vec![PreparedAgentCall {
                call,
                definition,
                target_snapshot: None,
            }],
        )
        .await
        .unwrap();
    let step = &steps[0];
    assert!(
        repo.reserve_step(&lease, step.id, step.version)
            .await
            .is_err()
    );
    let approved = repo
        .decide(owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    assert_eq!(approved.state, AgentStepState::Approved);
    assert!(
        repo.decide(owner, step.id, step.version, AgentDecision::Approve)
            .await
            .is_err()
    );
    repo.conversations.cancel(owner, run).await.unwrap();
    assert!(
        repo.reserve_step(&lease, step.id, approved.version)
            .await
            .is_err()
    );
    let stored = repo.steps(owner, run).await.unwrap();
    assert_eq!(stored[0].state, AgentStepState::Cancelled);
}

async fn configured_database() -> (Database, i64) {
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
    (db, i64::from(owner))
}
fn agent_input(version: i64) -> blinko_core::domain::agent_execution::CreateAgentRunInput {
    use blinko_core::domain::agent_execution::*;
    CreateAgentRunInput {
        capabilities_version: None,
        timezone: None,
        run_id: Uuid::new_v4(),
        text: "hello".into(),
        expected_version: version,
        model_id: None,
        parameters: Default::default(),
        tools: AgentToolSelection {
            builtin: vec!["notes.search".into()],
            remote: vec![],
        },
    }
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn mixed_mode_global_admission_and_message_fence() {
    use blinko_core::domain::conversations::*;
    use blinko_infra::agent::PostgresAgentRepository;
    let (db, owner) = configured_database().await;
    let agent = PostgresAgentRepository::new(db.pool().clone());
    let text = PostgresConversationRepository::new(db.pool().clone());
    let c = agent.create_conversation(owner, "".into()).await.unwrap();
    let first = agent.create_run(owner, c.id, agent_input(0)).await.unwrap();
    let mut other_runs = vec![];
    for _ in 0..3 {
        let c = text
            .create(owner, ConversationMode::Chat, "".into())
            .await
            .unwrap();
        let run = text
            .create_run(
                owner,
                c.id,
                CreateRunInput {
                    model_id: None,
                    run_id: Uuid::new_v4(),
                    text: "hi".into(),
                    expected_version: 0,
                    parameters: Default::default(),
                },
            )
            .await
            .unwrap();
        other_runs.push(run.id);
    }
    let fifth = agent.create_conversation(owner, "".into()).await.unwrap();
    assert!(matches!(
        agent.create_run(owner, fifth.id, agent_input(0)).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        text.get_run(owner, first.run.id).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        text.claim(owner, first.run.id).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        text.cancel(owner, first.run.id).await,
        Err(AppError::NotFound(_))
    ));
    for run in other_runs {
        text.cancel(owner, run).await.unwrap();
    }
    agent
        .conversations
        .cancel(owner, first.run.id)
        .await
        .unwrap();
    sqlx::query("INSERT INTO ai_messages(id,conversation_id,sequence,role,content,run_id,status) SELECT md5($1::text||n::text)::uuid,$1,n,'user','history',$2,'completed' FROM generate_series(3,500) n").bind(c.id).bind(first.run.id).execute(db.pool()).await.unwrap();
    assert!(matches!(
        agent.create_run(owner, c.id, agent_input(1)).await,
        Err(AppError::Conflict(_))
    ));
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn copy_0028_upgrades_without_rewriting_old_inputs() {
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("P8_RESTORE_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    let mut historical = sqlx::migrate!("./migrations");
    historical.migrations = historical
        .iter()
        .filter(|m| m.version <= 28)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    historical.run(db.pool()).await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let c = Uuid::new_v4();
    let run = Uuid::new_v4();
    let input = serde_json::json!({"run_id":run,"text":"old","expected_version":0,"parameters":{"temperature":null,"max_output_tokens":null,"top_k":null}});
    sqlx::query(
        "INSERT INTO ai_conversations(id,account_id,mode,title) VALUES($1,$2,'chat','old')",
    )
    .bind(c)
    .bind(owner)
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO ai_runs(id,conversation_id,account_id,input,user_message_id,assistant_message_id,status) VALUES($1,$2,$3,$4,$5,$6,'completed')").bind(run).bind(c).bind(owner).bind(&input).bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(db.pool()).await.unwrap();
    let before: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version,checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(db.pool())
            .await
            .unwrap();
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let after: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT version,checksum FROM _sqlx_migrations WHERE version<=28 ORDER BY version",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(before, after);
    let stored: serde_json::Value = sqlx::query_scalar("SELECT input FROM ai_runs WHERE id=$1")
        .bind(run)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(input, stored);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn reap_preserves_receipts_and_unknown_remote() {
    use blinko_core::domain::{agent::*, agent_execution::*};
    use blinko_infra::agent::PostgresAgentRepository;
    let (db, owner) = configured_database().await;
    let repo = PostgresAgentRepository::new(db.pool().clone());
    let c = repo.create_conversation(owner, "".into()).await.unwrap();
    let run = repo.create_run(owner, c.id, agent_input(0)).await.unwrap();
    let read = run.tools[0].clone();
    let mut remote = read.clone();
    remote.alias = "remote_0".into();
    remote.name = "remote_fixture".into();
    remote.effect = ToolEffect::ConfirmRemote;
    remote.source = ToolSource::Remote {
        server_id: 1,
        revision: 1,
        fingerprint: "fixture".into(),
        server_name: "fixture".into(),
        server_url: "http://127.0.0.1:9/mcp".into(),
    };
    sqlx::query("UPDATE ai_agent_runs SET tools=$2 WHERE run_id=$1")
        .bind(run.run.id)
        .bind(serde_json::json!([read, remote]))
        .execute(db.pool())
        .await
        .unwrap();
    let lease = repo.conversations.claim(owner, run.run.id).await.unwrap();
    let index = repo.begin_model_round(&lease).await.unwrap();
    let a = AgentToolCall {
        id: "a".into(),
        name: remote.alias.clone(),
        arguments: serde_json::json!({}),
    };
    let b = AgentToolCall {
        id: "b".into(),
        name: read.alias.clone(),
        arguments: serde_json::json!({"query":"test"}),
    };
    let response = AgentRound {
        content: String::new(),
        reasoning: String::new(),
        calls: vec![a.clone(), b.clone()],
        finish_reason: AgentFinishReason::ToolCalls,
        usage: Default::default(),
    };
    let steps = repo
        .record_round(
            &lease,
            index,
            response,
            vec![
                PreparedAgentCall {
                    call: a,
                    definition: remote,
                    target_snapshot: None,
                },
                PreparedAgentCall {
                    call: b,
                    definition: read,
                    target_snapshot: None,
                },
            ],
        )
        .await
        .unwrap();
    let approved = repo
        .decide(owner, steps[0].id, steps[0].version, AgentDecision::Approve)
        .await
        .unwrap();
    repo.reserve_step(&lease, approved.id, approved.version)
        .await
        .unwrap();
    repo.reserve_step(&lease, steps[1].id, steps[1].version)
        .await
        .unwrap();
    let outcome = AgentToolOutcome {
        content: "durable result".into(),
        is_error: false,
        certainty: OutcomeCertainty::Known,
        source_note_ids: vec![],
    };
    repo.finish_step(&lease, steps[1].id, outcome.clone())
        .await
        .unwrap();
    sqlx::query("UPDATE ai_runs SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(run.run.id)
        .execute(db.pool())
        .await
        .unwrap();
    let stored = repo.steps(owner, run.run.id).await.unwrap();
    assert_eq!(stored[0].state, AgentStepState::OutcomeUnknown);
    assert_eq!(
        stored[0].result.as_ref().unwrap().certainty,
        OutcomeCertainty::Unknown
    );
    assert_eq!(stored[1].state, AgentStepState::Succeeded);
    assert_eq!(stored[1].result.as_ref(), Some(&outcome));
}
