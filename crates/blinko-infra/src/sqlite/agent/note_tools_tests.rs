use super::{SqliteAgentRepository, note_tools::SqliteAgentNoteTools};
use blinko_core::domain::{agent::*, agent_execution::*, conversations::RunLease};
use uuid::Uuid;
async fn fixture() -> (SqliteAgentRepository, SqliteAgentNoteTools, RunLease) {
    let db = crate::sqlite::database::SqliteDatabase::open("sqlite::memory:")
        .await
        .unwrap();
    let pool = db.pool().clone();
    sqlx::query(
        "INSERT INTO accounts(id,name,password) VALUES(1,'owner','hash'),(2,'other','hash')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let c = Uuid::new_v4();
    let run = Uuid::new_v4();
    let token = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO ai_conversations(id,account_id,title,mode) VALUES(?1,1,'agent','agent')",
    )
    .bind(c.to_string())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO ai_runs(id,conversation_id,account_id,input,user_message_id,assistant_message_id,claimed,lease_token) VALUES(?1,?2,1,'{}',?3,?4,1,?5)").bind(run.to_string()).bind(c.to_string()).bind(Uuid::new_v4().to_string()).bind(Uuid::new_v4().to_string()).bind(token.to_string()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO ai_agent_runs(run_id,tools) VALUES(?1,?2)")
        .bind(run.to_string())
        .bind(sqlx::types::Json(
            blinko_core::application::agent::tools::builtin_tool_definitions(),
        ))
        .execute(&pool)
        .await
        .unwrap();
    (
        SqliteAgentRepository::new(pool.clone()),
        SqliteAgentNoteTools::new(pool),
        RunLease { run_id: run, token },
    )
}
async fn proposal(
    r: &SqliteAgentRepository,
    l: &RunLease,
    name: &str,
    args: serde_json::Value,
    target: Option<AgentNoteTarget>,
) -> AgentStep {
    let definition = blinko_core::application::agent::tools::builtin_tool_definitions()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap();
    let call = AgentToolCall {
        id: Uuid::new_v4().to_string(),
        name: definition.alias.clone(),
        arguments: args,
    };
    let round = r.begin_model_round(l).await.unwrap();
    r.record_round(
        l,
        round,
        AgentRound {
            content: String::new(),
            reasoning: String::new(),
            calls: vec![call.clone()],
            finish_reason: AgentFinishReason::Stop,
            usage: Default::default(),
        },
        vec![PreparedAgentCall {
            call,
            definition,
            target_snapshot: target,
        }],
    )
    .await
    .unwrap()
    .remove(0)
}
#[tokio::test]
async fn sqlite_agent_note_create_requires_current_approval_token_and_owner_receipt() {
    let (r, t, l) = fixture().await;
    let s = proposal(
        &r,
        &l,
        "notes.create",
        serde_json::json!({"content":"hello #tag"}),
        None,
    )
    .await;
    assert!(t.execute_approved(1, &l, s.id).await.is_err());
    assert!(
        r.decide(1, s.id, s.version + 1, AgentDecision::Approve)
            .await
            .is_err()
    );
    r.decide(1, s.id, s.version, AgentDecision::Approve)
        .await
        .unwrap();
    assert!(t.execute_approved(2, &l, s.id).await.is_err());
    let wrong = RunLease {
        run_id: l.run_id,
        token: Uuid::new_v4(),
    };
    assert!(t.execute_approved(1, &wrong, s.id).await.is_err());
    let done = t.execute_approved(1, &l, s.id).await.unwrap();
    assert_eq!(done.state, AgentStepState::Succeeded);
    let replay = t.execute_approved(1, &l, s.id).await.unwrap();
    assert_eq!(replay.id, done.id);
    assert_eq!(replay.version, done.version);
    assert_eq!(replay.state, done.state);
    assert_eq!(
        serde_json::to_value(&replay.result).unwrap(),
        serde_json::to_value(&done.result).unwrap()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM noteHistory")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}
#[tokio::test]
async fn sqlite_agent_note_update_stale_target_and_expired_approval_never_mutate() {
    let (r, t, l) = fixture().await;
    sqlx::query(
        "INSERT INTO notes(id,content,\"accountId\",\"updatedAt\") VALUES(10,'before',1,100)",
    )
    .execute(&r.pool)
    .await
    .unwrap();
    let target = t.prepare_target(1, 10).await.unwrap();
    let s = proposal(
        &r,
        &l,
        "notes.update_content",
        serde_json::json!({"note_id":10,"content":"after"}),
        Some(target),
    )
    .await;
    r.decide(1, s.id, s.version, AgentDecision::Approve)
        .await
        .unwrap();
    sqlx::query("UPDATE notes SET \"accountId\"=2,revision=revision+1 WHERE id=10")
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(t.execute_approved(1, &l, s.id).await.is_err());
    sqlx::query(
        "UPDATE notes SET \"accountId\"=1,revision=revision+1,\"updatedAt\"=101 WHERE id=10",
    )
    .execute(&r.pool)
    .await
    .unwrap();
    assert!(t.execute_approved(1, &l, s.id).await.is_err());
    sqlx::query("UPDATE notes SET \"updatedAt\"=100 WHERE id=10")
        .execute(&r.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE ai_agent_steps SET approval_expires_at=0 WHERE id=?1")
        .bind(s.id.to_string())
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(t.execute_approved(1, &l, s.id).await.is_err());
    let body: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=10")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(body, "before");
}
#[tokio::test]
async fn sqlite_agent_range_iana_ownership_statistics_and_source_revocation() {
    let (r, t, l) = fixture().await;
    let ms = chrono::DateTime::parse_from_rfc3339("2024-03-10T07:30:00Z")
        .unwrap()
        .timestamp_millis();
    sqlx::query("INSERT INTO notes(id,content,\"accountId\",\"createdAt\") VALUES(10,'mine',1,?1),(11,'foreign',2,?1)").bind(ms).execute(&r.pool).await.unwrap();
    let filter = serde_json::json!({"date_from":"2024-03-09","date_to":"2024-03-09","timezone":"America/Los_Angeles"});
    let out = t.read(1, "notes.summarize_range", &filter).await.unwrap();
    assert_eq!(out.source_note_ids, vec![10]);
    let material: serde_json::Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(material["matched_count"], 1);
    let stats = t.read(1, "notes.stats", &filter).await.unwrap();
    let stats: serde_json::Value = serde_json::from_str(&stats.content).unwrap();
    assert_eq!(stats["total_notes"], 1);
    sqlx::query("INSERT INTO ai_agent_insight_sources(run_id,note_id,revision) VALUES(?1,10,0)")
        .bind(l.run_id.to_string())
        .execute(&r.pool)
        .await
        .unwrap();
    assert_eq!(r.insight_status(1, l.run_id).await.unwrap(), "valid");
    sqlx::query("UPDATE notes SET revision=1 WHERE id=10")
        .execute(&r.pool)
        .await
        .unwrap();
    assert_eq!(r.insight_status(1, l.run_id).await.unwrap(), "changed");
    sqlx::query("UPDATE notes SET \"accountId\"=2,revision=revision+1 WHERE id=10")
        .execute(&r.pool)
        .await
        .unwrap();
    assert_eq!(r.insight_status(1, l.run_id).await.unwrap(), "unavailable");
}
#[tokio::test]
async fn sqlite_agent_write_receipt_history_metadata_and_rag_are_atomic() {
    let (r, t, l) = fixture().await;
    sqlx::query("INSERT INTO rag_generations(id,state,base_url,model,dimensions) VALUES(1,'active','https://unused.invalid','test',3)").execute(&r.pool).await.unwrap();
    sqlx::query("INSERT INTO rag_settings(id,enabled,active_generation) VALUES(1,1,1) ON CONFLICT(id) DO UPDATE SET enabled=1,active_generation=1").execute(&r.pool).await.unwrap();
    sqlx::query("INSERT INTO notes(id,content,metadata,\"accountId\",\"updatedAt\") VALUES(10,'before','{\"color\":\"blue\"}',1,100)").execute(&r.pool).await.unwrap();
    let target = t.prepare_target(1, 10).await.unwrap();
    let s = proposal(
        &r,
        &l,
        "notes.update_content",
        serde_json::json!({"note_id":10,"content":"after #new"}),
        Some(target),
    )
    .await;
    r.decide(1, s.id, s.version, AgentDecision::Approve)
        .await
        .unwrap();
    sqlx::query("CREATE TRIGGER reject_agent_receipt BEFORE UPDATE OF result ON ai_agent_steps WHEN NEW.result IS NOT NULL BEGIN SELECT RAISE(ABORT,'receipt rejected'); END").execute(&r.pool).await.unwrap();
    assert!(t.execute_approved(1, &l, s.id).await.is_err());
    let (body, metadata): (String, String) =
        sqlx::query_as("SELECT content,metadata FROM notes WHERE id=10")
            .fetch_one(&r.pool)
            .await
            .unwrap();
    assert_eq!(body, "before");
    assert_eq!(metadata, "{\"color\":\"blue\"}");
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM noteHistory")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(history, 0);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
    sqlx::query("DROP TRIGGER reject_agent_receipt")
        .execute(&r.pool)
        .await
        .unwrap();
    t.execute_approved(1, &l, s.id).await.unwrap();
    let (body, metadata): (String, String) =
        sqlx::query_as("SELECT content,metadata FROM notes WHERE id=10")
            .fetch_one(&r.pool)
            .await
            .unwrap();
    assert_eq!(body, "after #new");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&metadata).unwrap()["color"],
        "blue"
    );
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM noteHistory")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert!(history > 0);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind='embedding.upsert'")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 1);
}
