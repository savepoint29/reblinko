//! Durable v2 admission and whole-source revocation, never first-ten filtering.
use blinko_core::{
    domain::{agent::*, agent_execution::*, conversations::RunLease},
    ports::conversations::ConversationRepository,
};
use blinko_infra::{
    agent::{PostgresAgentNoteTools, PostgresAgentRepository},
    config::AppConfig,
    postgres::Database,
};
use serde_json::{Value, json};
use uuid::Uuid;
async fn fixture() -> (Database, PostgresAgentRepository, i64) {
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    sqlx::query("DELETE FROM config WHERE key IN ('p_ai.catalog.v1','p6.ai.provider.v1') AND \"userId\" IS NULL").execute(db.pool()).await.unwrap();
    let saved = blinko_infra::ai::config::ProviderConfig {
        enabled: true,
        protocol: "openai-compatible".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "test".into(),
        api_key: "fixture".into(),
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
    (db, repo, i64::from(owner))
}
fn input() -> CreateAgentRunInput {
    serde_json::from_value(json!({"run_id":Uuid::new_v4(),"text":"总结2024","expected_version":0,"capabilities_version":2,"timezone":"Asia/Shanghai","tools":{"builtin":["notes.summarize_range","notes.stats","interaction.ask_user"],"remote":[]}})).unwrap()
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn v2_metadata_is_durable_and_part_of_idempotent_identity() {
    let (_db, repo, owner) = fixture().await;
    let c = repo.create_conversation(owner, "".into()).await.unwrap();
    let q = input();
    let r = repo.create_run(owner, c.id, q.clone()).await.unwrap();
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["capabilities_version"], 2);
    assert_eq!(v["timezone"], "Asia/Shanghai");
    assert!(v["server_time"].as_str().is_some());
    assert_eq!(
        repo.create_run(owner, c.id, q.clone())
            .await
            .unwrap()
            .run
            .id,
        r.run.id
    );
    let mut changed = serde_json::to_value(&q).unwrap();
    changed["timezone"] = json!("UTC");
    assert!(
        repo.create_run(owner, c.id, serde_json::from_value(changed).unwrap())
            .await
            .is_err()
    );
    let c2 = repo.create_conversation(owner, "".into()).await.unwrap();
    let mut unknown = serde_json::to_value(input()).unwrap();
    unknown["timezone"] = json!("Not/AZone");
    assert!(
        repo.create_run(owner, c2.id, serde_json::from_value(unknown).unwrap())
            .await
            .is_err()
    );
    let mut legacy = serde_json::to_value(input()).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("capabilities_version");
    legacy.as_object_mut().unwrap().remove("timezone");
    assert!(
        repo.create_run(owner, c2.id, serde_json::from_value(legacy).unwrap())
            .await
            .is_err()
    );
}
async fn summary_step(
    db: &Database,
    repo: &PostgresAgentRepository,
    owner: i64,
) -> (Uuid, RunLease, AgentStep, Vec<i32>) {
    let c = repo.create_conversation(owner, "".into()).await.unwrap();
    let run = repo.create_run(owner, c.id, input()).await.unwrap();
    let lease = repo.conversations.claim(owner, run.run.id).await.unwrap();
    let ids:Vec<i32>=sqlx::query_scalar("INSERT INTO notes(\"accountId\",content,\"createdAt\") SELECT $1,'body','2024-06-01T12:00:00Z'::timestamptz FROM generate_series(1,12) RETURNING id").bind(owner as i32).fetch_all(db.pool()).await.unwrap();
    let def = run
        .tools
        .iter()
        .find(|t| t.name == "notes.summarize_range")
        .unwrap()
        .clone();
    let call = AgentToolCall {
        id: "range1".into(),
        name: def.alias.clone(),
        arguments: json!({"date_from":"2024-01-01","date_to":"2024-12-31","timezone":"Asia/Shanghai"}),
    };
    let round = repo.begin_model_round(&lease).await.unwrap();
    let step = repo
        .record_round(
            &lease,
            round,
            AgentRound {
                content: String::new(),
                reasoning: String::new(),
                calls: vec![call.clone()],
                finish_reason: AgentFinishReason::ToolCalls,
                usage: Default::default(),
            },
            vec![PreparedAgentCall {
                call: call.clone(),
                definition: def,
                target_snapshot: None,
            }],
        )
        .await
        .unwrap()
        .remove(0);
    let executing = repo
        .reserve_step(&lease, step.id, step.version)
        .await
        .unwrap();
    let outcome = PostgresAgentNoteTools::new(db.pool().clone())
        .read(owner, "notes.summarize_range", &call.arguments)
        .await
        .unwrap();
    let done = repo
        .finish_step(&lease, executing.id, outcome)
        .await
        .unwrap();
    (run.run.id, lease, done, ids)
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn all_twelve_sources_are_retained_and_late_revocation_redacts_whole_material() {
    let (db, repo, owner) = fixture().await;
    let (run, _lease, step, ids) = summary_step(&db, &repo, owner).await;
    assert_eq!(step.result.unwrap().source_note_ids.len(), 12);
    sqlx::query("UPDATE notes SET content=content||' edited' WHERE id=$1")
        .bind(ids[0])
        .execute(db.pool())
        .await
        .unwrap();
    let changed: Value = serde_json::to_value(repo.get_run(owner, run).await.unwrap()).unwrap();
    assert_eq!(changed["source_status"], "changed");
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(ids[11])
        .execute(db.pool())
        .await
        .unwrap();
    let steps = repo.steps(owner, run).await.unwrap();
    let v: Value = serde_json::from_str(&steps[0].result.as_ref().unwrap().content).unwrap();
    assert_eq!(v["source_unavailable"], true);
    let invalid: Value = serde_json::to_value(repo.get_run(owner, run).await.unwrap()).unwrap();
    assert_eq!(invalid["source_status"], "unavailable");
}

async fn question_step(repo: &PostgresAgentRepository, owner: i64) -> (Uuid, RunLease, AgentStep) {
    let c = repo.create_conversation(owner, "".into()).await.unwrap();
    let run = repo.create_run(owner, c.id, input()).await.unwrap();
    let lease = repo.conversations.claim(owner, run.run.id).await.unwrap();
    let def = run
        .tools
        .iter()
        .find(|t| t.name == "interaction.ask_user")
        .unwrap()
        .clone();
    let call = AgentToolCall {
        id: "ask1".into(),
        name: def.alias.clone(),
        arguments: json!({"question":"哪个月份？","options":["一月","二月"]}),
    };
    let index = repo.begin_model_round(&lease).await.unwrap();
    let step = repo
        .record_round(
            &lease,
            index,
            AgentRound {
                content: String::new(),
                reasoning: String::new(),
                calls: vec![call.clone()],
                finish_reason: AgentFinishReason::ToolCalls,
                usage: Default::default(),
            },
            vec![PreparedAgentCall {
                call,
                definition: def,
                target_snapshot: None,
            }],
        )
        .await
        .unwrap()
        .remove(0);
    (run.run.id, lease, step)
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn question_answers_are_distinct_from_write_approval_and_single_use() {
    use blinko_core::domain::insights::AgentAnswerInput;
    let (db, repo, owner) = fixture().await;
    let (run, _lease, step) = question_step(&repo, owner).await;
    assert_eq!(step.state, AgentStepState::AwaitingAnswer);
    assert!(
        repo.decide(owner, step.id, step.version, AgentDecision::Approve)
            .await
            .is_err()
    );
    let other: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let input = AgentAnswerInput {
        request_id: Uuid::new_v4(),
        expected_version: step.version,
        answer: "一月".into(),
    };
    assert!(
        repo.answer_question(i64::from(other), step.id, input.clone())
            .await
            .is_err()
    );
    let (left, right) = tokio::join!(
        repo.answer_question(owner, step.id, input.clone()),
        repo.answer_question(owner, step.id, input.clone())
    );
    let committed = left.unwrap();
    assert_eq!(committed.state, AgentStepState::Answered);
    assert_eq!(right.unwrap().version, committed.version);
    let mut changed = input.clone();
    changed.answer = "二月".into();
    assert!(repo.answer_question(owner, step.id, changed).await.is_err());
    repo.conversations.cancel(owner, run).await.unwrap();
    assert!(
        repo.answer_question(owner, step.id, input).await.is_ok(),
        "same accepted receipt remains safe after cancellation"
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM ai_agent_answers WHERE step_id=$1")
        .bind(step.id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 1);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn expired_or_cancelled_questions_reject_new_answers() {
    use blinko_core::domain::insights::AgentAnswerInput;
    let (db, repo, owner) = fixture().await;
    let (run, _lease, step) = question_step(&repo, owner).await;
    sqlx::query("UPDATE ai_agent_steps SET approval_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(step.id).execute(db.pool()).await.unwrap();
    let answer = AgentAnswerInput {
        request_id: Uuid::new_v4(),
        expected_version: step.version,
        answer: "一月".into(),
    };
    assert!(repo.answer_question(owner, step.id, answer).await.is_err());
    repo.conversations.cancel(owner, run).await.unwrap();
    let (run2, _, step2) = question_step(&repo, owner).await;
    repo.conversations.cancel(owner, run2).await.unwrap();
    let answer = AgentAnswerInput {
        request_id: Uuid::new_v4(),
        expected_version: step2.version,
        answer: "二月".into(),
    };
    assert!(repo.answer_question(owner, step2.id, answer).await.is_err());
    assert_eq!(
        repo.steps(owner, run2).await.unwrap()[0].state,
        AgentStepState::Cancelled
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn independent_statistics_survive_material_revocation() {
    let (db, repo, owner) = fixture().await;
    let (run, lease, _, ids) = summary_step(&db, &repo, owner).await;
    let details = repo.get_run(owner, run).await.unwrap();
    let def = details
        .tools
        .iter()
        .find(|t| t.name == "notes.stats")
        .unwrap()
        .clone();
    let call = AgentToolCall {
        id: "stats2".into(),
        name: def.alias.clone(),
        arguments: json!({"date_from":"2024-01-01","date_to":"2024-12-31","timezone":"Asia/Shanghai"}),
    };
    let round = repo.begin_model_round(&lease).await.unwrap();
    let step = repo
        .record_round(
            &lease,
            round,
            AgentRound {
                content: String::new(),
                reasoning: String::new(),
                calls: vec![call.clone()],
                finish_reason: AgentFinishReason::ToolCalls,
                usage: Default::default(),
            },
            vec![PreparedAgentCall {
                call: call.clone(),
                definition: def,
                target_snapshot: None,
            }],
        )
        .await
        .unwrap()
        .remove(0);
    let executing = repo
        .reserve_step(&lease, step.id, step.version)
        .await
        .unwrap();
    let outcome = PostgresAgentNoteTools::new(db.pool().clone())
        .read(owner, "notes.stats", &call.arguments)
        .await
        .unwrap();
    let expected = outcome.content.clone();
    repo.finish_step(&lease, executing.id, outcome)
        .await
        .unwrap();
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(ids[0])
        .execute(db.pool())
        .await
        .unwrap();
    let steps = repo.steps(owner, run).await.unwrap();
    let statistics = steps.iter().find(|s| s.name == "notes.stats").unwrap();
    assert_eq!(statistics.result.as_ref().unwrap().content, expected);
    // A remote tool with the same display name is not this independent SQL snapshot.
    sqlx::query("UPDATE ai_agent_steps SET source=$2 WHERE id=$1")
        .bind(statistics.id)
        .bind(json!({"kind":"remote","server_id":1,"revision":1,"fingerprint":"fixture"}))
        .execute(db.pool())
        .await
        .unwrap();
    let remote = repo.steps(owner, run).await.unwrap();
    assert!(
        remote
            .iter()
            .find(|s| s.id == statistics.id)
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .content
            .contains("source_unavailable")
    );

    assert!(
        steps
            .iter()
            .find(|s| s.name == "notes.summarize_range")
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .content
            .contains("source_unavailable")
    );
}
