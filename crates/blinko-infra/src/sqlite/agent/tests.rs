use super::*;
use blinko_core::domain::{agent::*, agent_execution::*, conversations::RunLease};
use uuid::Uuid;
async fn fixture() -> (SqliteAgentRepository, RunLease) {
    let database = crate::sqlite::database::SqliteDatabase::open("sqlite::memory:")
        .await
        .unwrap();
    let pool = database.pool().clone();
    sqlx::query("INSERT INTO accounts(id,name,password) VALUES(1,'one','hash'),(2,'two','hash')")
        .execute(&pool)
        .await
        .unwrap();
    let conversation = Uuid::new_v4();
    let run = Uuid::new_v4();
    let token = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO ai_conversations(id,account_id,title,mode) VALUES(?1,1,'agent','agent')",
    )
    .bind(conversation.to_string())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO ai_runs(id,conversation_id,account_id,input,user_message_id,assistant_message_id,claimed,lease_token) VALUES(?1,?2,1,'{}',?3,?4,1,?5)").bind(run.to_string()).bind(conversation.to_string()).bind(Uuid::new_v4().to_string()).bind(Uuid::new_v4().to_string()).bind(token.to_string()).execute(&pool).await.unwrap();
    let tools = blinko_core::application::agent::tools::builtin_tool_definitions();
    sqlx::query("INSERT INTO ai_agent_runs(run_id,tools) VALUES(?1,?2)")
        .bind(run.to_string())
        .bind(sqlx::types::Json(tools))
        .execute(&pool)
        .await
        .unwrap();
    (
        SqliteAgentRepository::new(pool),
        RunLease { run_id: run, token },
    )
}
fn round(calls: Vec<AgentToolCall>) -> AgentRound {
    AgentRound {
        content: String::new(),
        reasoning: String::new(),
        calls,
        finish_reason: AgentFinishReason::Stop,
        usage: Default::default(),
    }
}
#[tokio::test]
async fn sqlite_agent_stale_cancel_and_six_round_cap() {
    let (r, l) = fixture().await;
    let stale = RunLease {
        run_id: l.run_id,
        token: Uuid::new_v4(),
    };
    assert!(r.begin_model_round(&stale).await.is_err());
    for i in 1..=6 {
        assert_eq!(r.begin_model_round(&l).await.unwrap(), i);
        r.record_round(&l, i, round(vec![]), vec![]).await.unwrap();
    }
    assert!(r.begin_model_round(&l).await.is_err());
    sqlx::query("UPDATE ai_runs SET cancel_requested=1 WHERE id=?1")
        .bind(l.run_id.to_string())
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(r.set_phase(&l, AgentPhase::Model).await.is_err());
}
#[tokio::test]
async fn sqlite_agent_version_expiry_duplicate_and_remote_unknown() {
    let (r, l) = fixture().await;
    let mut definition = blinko_core::application::agent::tools::builtin_tool_definitions()
        .into_iter()
        .find(|t| t.name == "notes.create")
        .unwrap();
    definition.effect = ToolEffect::ConfirmRemote;
    sqlx::query("UPDATE ai_agent_runs SET tools=?1")
        .bind(sqlx::types::Json(vec![definition.clone()]))
        .execute(&r.pool)
        .await
        .unwrap();
    r.begin_model_round(&l).await.unwrap();
    let call = AgentToolCall {
        id: "same".into(),
        name: definition.alias.clone(),
        arguments: serde_json::json!({"content":"x"}),
    };
    let prepared = PreparedAgentCall {
        call: call.clone(),
        definition,
        target_snapshot: None,
    };
    let steps = r
        .record_round(&l, 1, round(vec![call]), vec![prepared])
        .await
        .unwrap();
    let s = &steps[0];
    assert!(
        r.decide(2, s.id, s.version, AgentDecision::Approve)
            .await
            .is_err()
    );
    assert!(
        r.decide(1, s.id, s.version + 1, AgentDecision::Approve)
            .await
            .is_err()
    );
    let approved = r
        .decide(1, s.id, s.version, AgentDecision::Approve)
        .await
        .unwrap();
    assert!(r.reserve_step(&l, s.id, s.version).await.is_err());
    r.reserve_step(&l, s.id, approved.version).await.unwrap();
    assert!(r.reserve_step(&l, s.id, approved.version).await.is_err());
    let done = r
        .finish_step(
            &l,
            s.id,
            AgentToolOutcome {
                content: "unknown".into(),
                certainty: OutcomeCertainty::Unknown,
                is_error: true,
                source_note_ids: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(done.state, AgentStepState::OutcomeUnknown);
    assert!(r.finish_step(&l, s.id, done.result.unwrap()).await.is_err());
}
