use blinko_infra::{config::AppConfig, postgres::Database};
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn migration_26_and_27_upgrade_preserves_legacy_rows() {
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("P8_RESTORE_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    let mut historical = sqlx::migrate!("./migrations");
    historical.migrations = historical
        .iter()
        .filter(|m| m.version <= 26)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    historical.run(db.pool()).await.unwrap();
    let id: i32 = sqlx::query_scalar(
        "INSERT INTO accounts(name,role) VALUES('ai-upgrade-owner','user') RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO config(key,config) VALUES('ai-upgrade-legacy','{\"preserved\":true}')",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let mut at27 = sqlx::migrate!("./migrations");
    at27.migrations = at27
        .iter()
        .filter(|m| m.version <= 27)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    at27.run(db.pool()).await.unwrap();
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO ai_conversations(id,account_id,title,mode) VALUES($1,$2,'Historical AI','chat')").bind(conversation).bind(id).execute(db.pool()).await.unwrap();
    for (index, status) in ["completed", "running"].into_iter().enumerate() {
        let run = Uuid::new_v4();
        let user = Uuid::new_v4();
        let assistant = Uuid::new_v4();
        let old_input = serde_json::json!({"run_id":run,"text":"old question","expected_version":0,"parameters":{"temperature":null,"max_output_tokens":null,"top_k":null}});
        sqlx::query("INSERT INTO ai_runs(id,conversation_id,account_id,input,user_message_id,assistant_message_id,status,model,protocol) VALUES($1,$2,$3,$4,$5,$6,$7,'historical-model','openai-compatible')").bind(run).bind(conversation).bind(id).bind(old_input).bind(user).bind(assistant).bind(status).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO ai_messages(id,conversation_id,sequence,role,content,run_id,status) VALUES($1,$2,$3,'user','old question',$4,'completed'),($5,$2,$3+1,'assistant','old saved answer',$4,$6)").bind(user).bind(conversation).bind((index*2+1) as i64).bind(run).bind(assistant).bind(status).execute(db.pool()).await.unwrap();
    }
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('ai_conversations') IS NOT NULL")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(exists);
    let name: String = sqlx::query_scalar("SELECT name FROM accounts WHERE id=$1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(name, "ai-upgrade-owner");
    let v: serde_json::Value =
        sqlx::query_scalar("SELECT config FROM config WHERE key='ai-upgrade-legacy'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(v["preserved"], true);
    let rows: Vec<(String, Option<serde_json::Value>, String)> = sqlx::query_as(
        "SELECT model,selection,status FROM ai_runs WHERE conversation_id=$1 ORDER BY status",
    )
    .bind(conversation)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|(model, selection, _)| model == "historical-model" && selection.is_none())
    );
    assert!(rows.iter().any(|(_, _, status)| status == "completed"));
    assert!(rows.iter().any(|(_, _, status)| status == "running"));
    let texts: Vec<String> = sqlx::query_scalar(
        "SELECT content FROM ai_messages WHERE conversation_id=$1 AND role='assistant'",
    )
    .bind(conversation)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(texts, vec!["old saved answer", "old saved answer"]);
    let repository = PostgresConversationRepository::new(db.pool().clone());
    let messages = repository
        .messages(i64::from(id), conversation, None, 100)
        .await
        .unwrap();
    assert!(messages.items.iter().all(|m| m.selection.is_none()
        && m.model == "historical-model"
        && m.protocol == "openai-compatible"));
}
use blinko_core::{
    AppError, domain::conversations::*, ports::conversations::ConversationRepository,
};
use blinko_infra::conversations::PostgresConversationRepository;
use uuid::Uuid;
async fn fixture() -> (PostgresConversationRepository, i64, i64) {
    let mut c = AppConfig::from_env().unwrap();
    c.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&c).await.unwrap();
    db.migrate().await.unwrap();
    sqlx::query("DELETE FROM config WHERE key IN ('p_ai.catalog.v1','p6.ai.provider.v1') AND \"userId\" IS NULL").execute(db.pool()).await.unwrap();
    let config = blinko_infra::ai::config::ProviderConfig {
        enabled: true,
        protocol: "openai-compatible".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "fixture-model".into(),
        api_key: "fixture-secret".into(),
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
    let a: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let b: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    (
        PostgresConversationRepository::new(db.pool().clone()),
        i64::from(a),
        i64::from(b),
    )
}
fn input(v: i64) -> CreateRunInput {
    CreateRunInput {
        model_id: None,
        run_id: Uuid::new_v4(),
        text: "hello".into(),
        expected_version: v,
        parameters: GenerationParameters::default(),
    }
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn owner_cannot_read_other_conversation_or_run() {
    let (r, a, b) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    assert!(matches!(r.get(b, c.id).await, Err(AppError::NotFound(_))));
    assert!(matches!(
        r.get_run(b, run.id).await,
        Err(AppError::NotFound(_))
    ));
    assert!(r.messages(b, c.id, None, 100).await.is_err());
    assert!(r.cancel(b, run.id).await.is_err());
    let own = r
        .create(b, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let mut duplicate = input(0);
    duplicate.run_id = run.id;
    assert!(
        matches!(
            r.create_run(b, own.id, duplicate).await,
            Err(AppError::NotFound(_))
        ),
        "foreign run IDs must not disclose existence via409"
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn repeat_run_id_returns_same_messages() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let i = input(0);
    let first = r.create_run(a, c.id, i.clone()).await.unwrap();
    let again = r.create_run(a, c.id, i).await.unwrap();
    assert_eq!(first.id, again.id);
    assert_eq!(r.messages(a, c.id, None, 100).await.unwrap().items.len(), 2);
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn changed_payload_same_id_conflicts() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let mut i = input(0);
    r.create_run(a, c.id, i.clone()).await.unwrap();
    i.text = "different".into();
    assert!(matches!(
        r.create_run(a, c.id, i).await,
        Err(AppError::Conflict(_))
    ));
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn concurrent_admission_enforces_one_and_four() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let (x, y) = tokio::join!(
        r.create_run(a, c.id, input(0)),
        r.create_run(a, c.id, input(0))
    );
    assert_eq!(usize::from(x.is_ok()) + usize::from(y.is_ok()), 1);
    for _ in 0..3 {
        let c = r
            .create(a, ConversationMode::Chat, "".into())
            .await
            .unwrap();
        r.create_run(a, c.id, input(0)).await.unwrap();
    }
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    assert!(r.create_run(a, c.id, input(0)).await.is_err());
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn claim_exactly_once() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    let (x, y) = tokio::join!(r.claim(a, run.id), r.claim(a, run.id));
    assert_eq!(usize::from(x.is_ok()) + usize::from(y.is_ok()), 1);
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn delete_active_run_is_conflict() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    assert!(matches!(
        r.delete(a, c.id, 1).await,
        Err(AppError::Conflict(_))
    ));
    r.cancel(a, run.id).await.unwrap();
    r.delete(a, c.id, 1).await.unwrap();
    assert!(r.get(a, c.id).await.is_err());
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn expired_lease_cannot_checkpoint_or_finish() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    let lease = r.claim(a, run.id).await.unwrap();
    r.checkpoint(&lease, "durable", "reason").await.unwrap();
    sqlx::query("UPDATE ai_runs SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(run.id)
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(r.checkpoint(&lease, "late", "").await.is_err());
    assert!(
        r.finish(
            &lease,
            RunOutcome {
                status: RunStatus::Completed,
                error: None,
                usage: None,
                finish_reason: None
            }
        )
        .await
        .is_err()
    );
    assert_eq!(
        r.get_run(a, run.id).await.unwrap().status,
        RunStatus::Interrupted
    );
    let msgs = r.messages(a, c.id, None, 100).await.unwrap();
    assert_eq!(msgs.items[1].content, "durable");
    assert_eq!(msgs.items[1].status, RunStatus::Interrupted);
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn sources_hide_deleted_or_foreign_notes() {
    let (r, a, b) = fixture().await;
    let c = r
        .create(a, ConversationMode::Notes, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    let lease = r.claim(a, run.id).await.unwrap();
    let id: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('private',$1) RETURNING id",
    )
    .bind(b)
    .fetch_one(&r.pool)
    .await
    .unwrap();
    r.set_sources(
        &lease,
        vec![ConversationSource {
            note_id: i64::from(id),
            chunk_index: 0,
            citation: "N1:C0".into(),
            content: "private".into(),
            distance: 0.0,
        }],
    )
    .await
    .unwrap();
    assert!(
        r.messages(a, c.id, None, 100).await.unwrap().items[1]
            .sources
            .is_empty()
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn sequence_and_message_cap_are_atomic() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    r.cancel(a, run.id).await.unwrap();
    sqlx::query("INSERT INTO ai_messages(id,conversation_id,sequence,role,content,run_id,status) SELECT gen_random_uuid(),$1,n,'assistant','x',$2,'completed' FROM generate_series(3,500) n").bind(c.id).bind(run.id).execute(&r.pool).await.unwrap();
    assert!(r.create_run(a, c.id, input(1)).await.is_err());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_messages WHERE conversation_id=$1")
            .bind(c.id)
            .fetch_one(&r.pool)
            .await
            .unwrap();
    assert_eq!(count, 500);
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn terminal_run_cannot_reopen() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    let lease = r.claim(a, run.id).await.unwrap();
    r.finish(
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
    assert!(r.claim(a, run.id).await.is_err());
    assert!(r.checkpoint(&lease, "late", "").await.is_err());
    assert!(
        r.finish(
            &lease,
            RunOutcome {
                status: RunStatus::Running,
                error: None,
                usage: None,
                finish_reason: None
            }
        )
        .await
        .is_err()
    );
    assert_eq!(
        r.cancel(a, run.id).await.unwrap().status,
        RunStatus::Completed
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn checkpoint_enforces_exact_utf8_body_bound() {
    let (r, a, _) = fixture().await;
    let c = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let run = r.create_run(a, c.id, input(0)).await.unwrap();
    let lease = r.claim(a, run.id).await.unwrap();
    let block = "é".repeat(2048);
    for _ in 0..256 {
        r.checkpoint(&lease, &block, "").await.unwrap();
    }
    assert!(r.checkpoint(&lease, "é", "").await.is_err());
    let m = r.messages(a, c.id, None, 100).await.unwrap();
    assert_eq!(m.items[1].content.len(), 1048576);
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn model_choice_is_part_of_run_identity() {
    let (r, a, _) = fixture().await;
    let mut c = blinko_infra::ai::catalog::load(&r.pool)
        .await
        .unwrap()
        .definition;
    let mut m = c.models[0].clone();
    m.id = Uuid::new_v4();
    m.model = "selected-fixture".into();
    let chosen = m.id;
    c.models.push(m);
    blinko_infra::ai::catalog::save(&r.pool, c.revision, c, Default::default())
        .await
        .unwrap();
    let conversation = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let mut i = input(0);
    i.model_id = Some(chosen);
    let first = r.create_run(a, conversation.id, i.clone()).await.unwrap();
    let selection = first.selection.as_ref().unwrap();
    assert_eq!(selection.model_id, Some(chosen));
    assert_eq!(selection.model, "selected-fixture");
    assert_eq!(first.model, "selected-fixture");
    let repeat = r.create_run(a, conversation.id, i.clone()).await.unwrap();
    assert_eq!(first.id, repeat.id);
    assert_eq!(first.assistant_message_id, repeat.assistant_message_id);
    let messages = r.messages(a, conversation.id, None, 100).await.unwrap();
    assert_eq!(
        messages.items[1].selection.as_ref().unwrap().model_id,
        Some(chosen)
    );
    let serialized = serde_json::to_string(&first).unwrap();
    assert!(!serialized.contains("fixture-secret"));
    assert!(!serialized.contains("http://"));
    i.model_id = None;
    assert!(matches!(
        r.create_run(a, conversation.id, i).await,
        Err(blinko_core::AppError::Conflict(_))
    ));
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn default_retry_keeps_original_selection() {
    let (r, a, _) = fixture().await;
    let conversation = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let i = input(0);
    assert!(
        serde_json::to_value(&i).unwrap().get("model_id").is_none(),
        "None must preserve old request identity"
    );
    let first = r.create_run(a, conversation.id, i.clone()).await.unwrap();
    let original = first.selection.clone().unwrap();
    let mut c = blinko_infra::ai::catalog::load(&r.pool)
        .await
        .unwrap()
        .definition;
    let mut replacement = c.models[0].clone();
    replacement.id = Uuid::new_v4();
    replacement.model = "changed-after-create".into();
    assert_ne!(original.model_id, Some(replacement.id));
    c.defaults.chat = Some(replacement.id);
    c.models.push(replacement);
    blinko_infra::ai::catalog::save(&r.pool, c.revision, c, Default::default())
        .await
        .unwrap();
    let repeated = r.create_run(a, conversation.id, i).await.unwrap();
    assert_eq!(repeated.id, first.id);
    assert_eq!(repeated.selection.unwrap(), original);
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn admission_persists_one_committed_selection() {
    let (r, a, _) = fixture().await;
    let conversation = r
        .create(a, ConversationMode::Chat, "".into())
        .await
        .unwrap();
    let mut c = blinko_infra::ai::catalog::load(&r.pool)
        .await
        .unwrap()
        .definition;
    let before = c.revision;
    c.models[0].model = "new-racing-model".into();
    c.models[0].budget.context_window = 4096;
    let (saved, run) = tokio::join!(
        blinko_infra::ai::catalog::save(&r.pool, before, c, Default::default()),
        r.create_run(a, conversation.id, input(0))
    );
    saved.unwrap();
    let run = run.unwrap();
    let s = run.selection.unwrap();
    if s.configuration_revision == Some(before) {
        assert_eq!(s.model, "fixture-model");
        assert_eq!(s.budget.context_window, 16000);
    } else {
        assert_eq!(s.configuration_revision, Some(before + 1));
        assert_eq!(s.model, "new-racing-model");
        assert_eq!(s.budget.context_window, 4096);
    }
}
