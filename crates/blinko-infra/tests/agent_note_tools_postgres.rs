use blinko_core::{
    domain::{
        agent::*,
        agent_execution::*,
        conversations::RunLease,
        note::{NewNote, NotePatch},
    },
    ports::{conversations::ConversationRepository, notes::NoteRepository},
};
use blinko_infra::{
    agent::{PostgresAgentNoteTools, PostgresAgentRepository},
    config::AppConfig,
    notes::PostgresNoteRepository,
    postgres::Database,
};
use uuid::Uuid;
struct Fixture {
    db: Database,
    repo: PostgresAgentRepository,
    tools: PostgresAgentNoteTools,
    owner: i64,
    lease: RunLease,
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
    let repo = PostgresAgentRepository::new(db.pool().clone());
    let tools = PostgresAgentNoteTools::new(db.pool().clone());
    let c = repo.create_conversation(owner, "".into()).await.unwrap();
    let run = repo
        .create_run(
            owner,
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
                    builtin: vec![
                        "notes.create".into(),
                        "notes.update_content".into(),
                        "notes.get".into(),
                        "notes.search".into(),
                    ],
                    remote: vec![],
                },
            },
        )
        .await
        .unwrap();
    let lease = repo.conversations.claim(owner, run.run.id).await.unwrap();
    Fixture {
        db,
        repo,
        tools,
        owner,
        lease,
    }
}
async fn propose(f: &Fixture, name: &str, arguments: serde_json::Value) -> AgentStep {
    let definition = blinko_core::application::agent::tools::builtin_tool_definitions()
        .into_iter()
        .find(|d| d.name == name)
        .unwrap();
    let target_snapshot = if name == "notes.update_content" {
        Some(
            f.tools
                .prepare_target(f.owner, arguments["note_id"].as_i64().unwrap())
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let call = AgentToolCall {
        id: Uuid::new_v4().to_string(),
        name: definition.alias.clone(),
        arguments,
    };
    let index = f.repo.begin_model_round(&f.lease).await.unwrap();
    let round = AgentRound {
        content: String::new(),
        reasoning: String::new(),
        calls: vec![call.clone()],
        finish_reason: AgentFinishReason::ToolCalls,
        usage: Default::default(),
    };
    f.repo
        .record_round(
            &f.lease,
            index,
            round,
            vec![PreparedAgentCall {
                call,
                definition,
                target_snapshot,
            }],
        )
        .await
        .unwrap()
        .remove(0)
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn double_executor_and_lost_result_do_not_duplicate() {
    let f = fixture().await;
    let step = propose(
        &f,
        "notes.create",
        serde_json::json!({"content":"hello #agent"}),
    )
    .await;
    assert!(
        f.tools
            .execute_approved(f.owner, &f.lease, step.id)
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    f.repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        f.tools.execute_approved(f.owner, &f.lease, step.id),
        f.tools.execute_approved(f.owner, &f.lease, step.id)
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.state, AgentStepState::Succeeded);
    assert_eq!(first.result, second.result);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn edit_after_approval_conflicts_without_overwrite() {
    let f = fixture().await;
    let notes = PostgresNoteRepository::new(f.db.pool().clone());
    let original = notes
        .create_owned(
            f.owner,
            &NewNote {
                content: "before".into(),
                is_top: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let step = propose(
        &f,
        "notes.update_content",
        serde_json::json!({"note_id":original.id,"content":"agent edit"}),
    )
    .await;
    f.repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    notes
        .update_owned(
            f.owner,
            original.id,
            &NotePatch {
                content: Some("newer human edit".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        f.tools
            .execute_approved(f.owner, &f.lease, step.id)
            .await
            .is_err()
    );
    let current = notes
        .find_owned(f.owner, original.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.content, "newer human edit");
    assert_eq!(current.created_at_millis, original.created_at_millis);
    assert!(current.is_top);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn read_tools_respect_owner_recycle_and_explicit_pagination() {
    let f = fixture().await;
    let notes = PostgresNoteRepository::new(f.db.pool().clone());
    let note = notes
        .create_owned(
            f.owner,
            &NewNote {
                content: "你".repeat(4500),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let first = f
        .tools
        .read(
            f.owner,
            "notes.get",
            &serde_json::json!({"note_id":note.id}),
        )
        .await
        .unwrap();
    let first: serde_json::Value = serde_json::from_str(&first.content).unwrap();
    assert_eq!(first["content"].as_str().unwrap().chars().count(), 4000);
    assert_eq!(first["next_offset"], 4000);
    assert_eq!(first["has_more"], true);
    let second = f
        .tools
        .read(
            f.owner,
            "notes.get",
            &serde_json::json!({"note_id":note.id,"offset":4000}),
        )
        .await
        .unwrap();
    let second: serde_json::Value = serde_json::from_str(&second.content).unwrap();
    assert_eq!(second["content"].as_str().unwrap().chars().count(), 500);
    assert_eq!(second["has_more"], false);
    assert!(
        f.tools
            .read(
                f.owner + 100000,
                "notes.get",
                &serde_json::json!({"note_id":note.id})
            )
            .await
            .is_err()
    );
    notes
        .update_owned(
            f.owner,
            note.id,
            &NotePatch {
                is_recycle: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        f.tools
            .read(
                f.owner,
                "notes.get",
                &serde_json::json!({"note_id":note.id})
            )
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn create_receipt_and_note_are_one_transaction() {
    let f = fixture().await;
    let step = propose(
        &f,
        "notes.create",
        serde_json::json!({"content":"atomic #rollback"}),
    )
    .await;
    f.repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    let jobs_before: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    let tags_before: i64 = sqlx::query_scalar("SELECT count(*) FROM tag")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    sqlx::raw_sql("CREATE FUNCTION agent_test_reject_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.state='succeeded' THEN RAISE EXCEPTION 'isolated receipt fault'; END IF; RETURN NEW; END $$; CREATE TRIGGER agent_test_reject_receipt BEFORE UPDATE ON ai_agent_steps FOR EACH ROW EXECUTE FUNCTION agent_test_reject_receipt();").execute(f.db.pool()).await.unwrap();
    assert!(
        f.tools
            .execute_approved(f.owner, &f.lease, step.id)
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    let jobs_after: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(jobs_before, jobs_after);
    let tags_after: i64 = sqlx::query_scalar("SELECT count(*) FROM tag")
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(tags_before, tags_after);
    sqlx::raw_sql("DROP TRIGGER agent_test_reject_receipt ON ai_agent_steps; DROP FUNCTION agent_test_reject_receipt();").execute(f.db.pool()).await.unwrap();
    let result = f
        .tools
        .execute_approved(f.owner, &f.lease, step.id)
        .await
        .unwrap();
    assert_eq!(result.state, AgentStepState::Succeeded);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn approved_edit_preserves_metadata_and_history_visibility() {
    let f = fixture().await;
    let notes = PostgresNoteRepository::new(f.db.pool().clone());
    let original = notes
        .create_owned(
            f.owner,
            &NewNote {
                content: "old body".into(),
                note_type: 1,
                is_share: true,
                is_top: true,
                metadata: Some(serde_json::json!({"keep":true})),
                created_at_millis: Some(1600000000000),
                updated_at_millis: Some(1600000001000),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let step = propose(
        &f,
        "notes.update_content",
        serde_json::json!({"note_id":original.id,"content":"new body #agent"}),
    )
    .await;
    f.repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    f.tools
        .execute_approved(f.owner, &f.lease, step.id)
        .await
        .unwrap();
    let current = notes
        .find_owned(f.owner, original.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.content, "new body #agent");
    assert_eq!(current.created_at_millis, original.created_at_millis);
    assert!(current.updated_at_millis > original.updated_at_millis);
    assert_eq!(current.note_type, 1);
    assert!(current.is_share && current.is_top);
    assert_eq!(current.metadata, original.metadata);
    let history: Vec<String> = sqlx::query_scalar(
        "SELECT content FROM \"noteHistory\" WHERE \"noteId\"=$1 ORDER BY version",
    )
    .bind(original.id as i32)
    .fetch_all(f.db.pool())
    .await
    .unwrap();
    assert_eq!(history, vec!["old body"]);
    notes
        .update_owned(
            f.owner,
            original.id,
            &NotePatch {
                is_recycle: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let stored = f.repo.steps(f.owner, f.lease.run_id).await.unwrap();
    assert_eq!(stored[0].state, AgentStepState::Succeeded);
    assert!(stored[0].target_snapshot.is_none());
    assert!(stored[0].arguments.get("content").is_none());
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn blocked_write_cannot_outlive_cancel() {
    let f = fixture().await;
    let step = propose(
        &f,
        "notes.create",
        serde_json::json!({"content":"blocked write"}),
    )
    .await;
    f.repo
        .decide(f.owner, step.id, step.version, AgentDecision::Approve)
        .await
        .unwrap();
    let mut blocker = f.db.pool().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(1413564243,$1)")
        .bind(f.owner as i32)
        .execute(&mut *blocker)
        .await
        .unwrap();
    let start = tokio::time::Instant::now();
    assert!(
        f.tools
            .execute_approved(f.owner, &f.lease, step.id)
            .await
            .is_err()
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    f.repo
        .conversations
        .cancel(f.owner, f.lease.run_id)
        .await
        .unwrap();
    blocker.rollback().await.unwrap();
    assert!(
        f.tools
            .execute_approved(f.owner, &f.lease, step.id)
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(f.owner)
        .fetch_one(f.db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
}
