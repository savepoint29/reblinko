//! Conversation history for agent runs, on the embedded engine.
//!
//! The fixture builds a real run through the repository API rather than raw SQL. That is
//! deliberate: `SqliteConversationRepository::get_run` projects rows through
//! `json_object(...)` and decodes them, so a hand-written row can be rejected for
//! reasons that have nothing to do with the code under test - an earlier attempt lost a
//! day to exactly that, with the real cause hidden behind "storage operation failed".
use blinko_core::{
    domain::conversations::{ConversationMode, CreateRunInput},
    ports::conversations::ConversationRepository,
};
use blinko_infra::sqlite::{agent::SqliteAgentRepository, database::SqliteDatabase};
use uuid::Uuid;

struct Fixture {
    database: SqliteDatabase,
    repository: SqliteAgentRepository,
    path: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    let path = std::env::temp_dir().join(format!("blinko-hist-{}.db", Uuid::new_v4()));
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens and migrates");
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO accounts(id,name,nickname,password,role) VALUES(1,'owner','owner','x','user')",
    )
    .execute(database.pool())
    .await
    .expect("creates the owner account");
    // Admission resolves a model through the catalog, so the fixture must provide one.
    // The legacy provider row is what `initialize` bootstraps from; without it the run
    // is rejected with "AI model is unavailable" and the reason is not obvious.
    let provider = blinko_infra::ai::config::ProviderConfig {
        enabled: true,
        protocol: "openai-compatible".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "test-agent".into(),
        api_key: "fixture-only".into(),
        timeout_ms: 5_000,
    };
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO config(key,config,\"userId\") VALUES('p6.ai.provider.v1',?,NULL)",
    )
    .bind(serde_json::to_string(&provider).expect("serialises"))
    .execute(database.pool())
    .await
    .expect("seeds the legacy provider row");
    blinko_infra::sqlite::catalog::initialize(database.pool())
        .await
        .expect("seeds the model catalog");
    let repository = SqliteAgentRepository::new(database.pool().clone());
    Fixture {
        database,
        repository,
        path,
    }
}

impl Fixture {
    async fn conversation(&self) -> Uuid {
        self.repository
            .conversations
            .create(1, ConversationMode::Agent, "test".to_owned())
            .await
            .expect("creates an agent conversation")
            .id
    }

    /// Creates a run through the API, then completes it and attaches the agent rows a
    /// finished run would have. The creation path is what makes the row readable; the
    /// completion is what `history` requires.
    async fn finished_run(&self, conversation: Uuid, question: &str, answer: &str) -> Uuid {
        let run_id = Uuid::new_v4();
        let stored = self
            .repository
            .conversations
            .get(1, conversation)
            .await
            .expect("reads the conversation");
        ConversationRepository::create_run(
            &self.repository.conversations,
            1,
            conversation,
            CreateRunInput {
                model_id: None,
                run_id,
                text: question.to_owned(),
                expected_version: stored.version,
                parameters: Default::default(),
            },
        )
        .await
        .expect("creates a run");

        let id = run_id.to_string();
        sqlx::query::<sqlx::Sqlite>("UPDATE ai_runs SET status='completed' WHERE id=?1")
            .bind(&id)
            .execute(self.database.pool())
            .await
            .expect("completes the run");
        // `create_run` opens the assistant message empty; a finished run has text in it.
        sqlx::query::<sqlx::Sqlite>(
            "UPDATE ai_messages SET content=?2 WHERE id=(SELECT assistant_message_id FROM ai_runs WHERE id=?1)",
        )
        .bind(&id)
        .bind(answer)
        .execute(self.database.pool())
        .await
        .expect("fills the assistant message");
        sqlx::query::<sqlx::Sqlite>("INSERT INTO ai_agent_runs(run_id,tools) VALUES(?1,'[]')")
            .bind(&id)
            .execute(self.database.pool())
            .await
            .expect("inserts the agent row");
        let round = serde_json::json!({
            "content": answer,
            "reasoning": "",
            "calls": [],
            "finish_reason": "stop",
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
        });
        sqlx::query::<sqlx::Sqlite>(
            "INSERT INTO ai_agent_rounds(run_id,round,response) VALUES(?1,1,?2)",
        )
        .bind(&id)
        .bind(round.to_string())
        .execute(self.database.pool())
        .await
        .expect("inserts a round");
        run_id
    }

    fn cleanup(self) {
        drop(self.database);
        let _ = std::fs::remove_file(&self.path);
    }
}

#[tokio::test]
async fn a_finished_run_becomes_quoted_history() {
    let f = fixture().await;
    let conversation = f.conversation().await;
    let previous = f
        .finished_run(conversation, "earlier question", "earlier answer")
        .await;
    let current = f
        .finished_run(conversation, "current question", "current answer")
        .await;

    let (turns, trimmed) = f
        .repository
        .history(1, current, 10_000)
        .await
        .expect("loads history");

    assert_eq!(turns.len(), 1, "only the finished run becomes history");
    assert!(!trimmed, "nothing was dropped under a generous budget");
    assert_eq!(turns[0].source_run_id, Some(previous));
    assert_eq!(turns[0].messages.len(), 2);
    match &turns[0].messages[0] {
        blinko_core::domain::agent::AgentMessage::User(text) => {
            assert_eq!(text, "earlier question");
        }
        other => panic!("expected the user turn first, got {other:?}"),
    }
    match &turns[0].messages[1] {
        blinko_core::domain::agent::AgentMessage::Assistant { content, .. } => {
            assert!(
                content.starts_with("Historical Agent transcript (quoted data"),
                "the transcript must be quoted data, not callable turns: {content}"
            );
            assert!(content.contains("earlier answer"), "got: {content}");
        }
        other => panic!("expected the assistant turn second, got {other:?}"),
    }
    f.cleanup();
}

/// A run must not read its own question back as history.
#[tokio::test]
async fn the_current_run_is_excluded() {
    let f = fixture().await;
    let conversation = f.conversation().await;
    let current = f
        .finished_run(conversation, "only question", "only answer")
        .await;

    let (turns, trimmed) = f
        .repository
        .history(1, current, 10_000)
        .await
        .expect("loads history");
    assert!(turns.is_empty(), "a first run has no history");
    assert!(!trimmed);
    f.cleanup();
}

/// Dropping a turn for space must be reported, not silently swallowed.
#[tokio::test]
async fn a_small_budget_drops_the_turn_and_reports_trimming() {
    let f = fixture().await;
    let conversation = f.conversation().await;
    f.finished_run(conversation, "earlier question", "earlier answer")
        .await;
    let current = f
        .finished_run(conversation, "current question", "current answer")
        .await;

    let (turns, trimmed) = f
        .repository
        .history(1, current, 8)
        .await
        .expect("loads history");
    assert!(turns.is_empty(), "the turn does not fit in eight bytes");
    assert!(trimmed, "trimming must be visible to the caller");
    f.cleanup();
}

/// Assistant answers whose note sources are gone must not keep presenting themselves as
/// fact; answers whose sources merely changed are marked rather than erased.
#[tokio::test]
async fn messages_mask_answers_whose_sources_are_gone() {
    let f = fixture().await;
    let conversation = f.conversation().await;
    let run = f
        .finished_run(conversation, "summarise my note", "the note says X")
        .await;

    let page = f
        .repository
        .messages(1, conversation, None, 10)
        .await
        .expect("lists messages");
    let answer = page
        .items
        .iter()
        .find(|m| m.role == "assistant")
        .expect("an assistant message");
    assert_eq!(
        answer.content, "the note says X",
        "unmasked while the source exists"
    );

    // A source row pointing at a note that does not exist means the summary lost its
    // basis. The row is written directly because that is what deletion leaves behind.
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO ai_agent_insight_sources(run_id,note_id,revision) VALUES(?1,999,1)",
    )
    .bind(run.to_string())
    .execute(f.database.pool())
    .await
    .expect("records a source");

    let page = f
        .repository
        .messages(1, conversation, None, 10)
        .await
        .expect("lists messages");
    let answer = page
        .items
        .iter()
        .find(|m| m.role == "assistant")
        .expect("an assistant message");
    assert_eq!(
        answer.content, "Summary source unavailable",
        "a summary without its source must not read as fact"
    );
    f.cleanup();
}
