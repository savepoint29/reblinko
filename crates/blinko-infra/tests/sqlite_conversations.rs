use blinko_core::{
    AppError, domain::conversations::*, ports::conversations::ConversationRepository,
};
use blinko_infra::sqlite::{catalog, conversations::SqliteConversationRepository};
use uuid::Uuid;
async fn fixture() -> SqliteConversationRepository {
    let database = blinko_infra::sqlite::database::SqliteDatabase::open("sqlite::memory:")
        .await
        .unwrap();
    let pool = database.pool().clone();
    sqlx::query("INSERT INTO accounts(id,name,password) VALUES(1,'one','hash'),(2,'two','hash')")
        .execute(&pool)
        .await
        .unwrap();
    let legacy = serde_json::json!({"enabled":true,"protocol":"openai-compatible","base_url":"http://127.0.0.1:9/v1","model":"fixture-model","api_key":"fixture-secret","timeout_ms":5000});
    sqlx::query("INSERT INTO config(key,config,userId) VALUES('p6.ai.provider.v1',?1,NULL)")
        .bind(legacy.to_string())
        .execute(&pool)
        .await
        .unwrap();
    catalog::initialize(&pool).await.unwrap();
    SqliteConversationRepository::new(pool)
}
fn input(version: i64) -> CreateRunInput {
    CreateRunInput {
        run_id: Uuid::new_v4(),
        text: "hello".into(),
        expected_version: version,
        model_id: None,
        parameters: Default::default(),
    }
}
#[tokio::test]
async fn owner_versions_replay_lease_and_revoked_sources() {
    let r = fixture().await;
    let c = r
        .create(1, ConversationMode::Notes, String::new())
        .await
        .unwrap();
    assert!(matches!(r.get(2, c.id).await, Err(AppError::NotFound(_))));
    assert!(
        r.create(1, ConversationMode::Agent, String::new())
            .await
            .is_err()
    );
    let i = input(0);
    let run = r.create_run(1, c.id, i.clone()).await.unwrap();
    assert_eq!(run.model, "fixture-model");
    assert_eq!(r.create_run(1, c.id, i.clone()).await.unwrap().id, run.id);
    let mut different = i;
    different.text = "changed".into();
    assert!(matches!(
        r.create_run(1, c.id, different).await,
        Err(AppError::Conflict(_))
    ));
    assert!(r.rename(1, c.id, 0, "stale".into()).await.is_err());
    assert_eq!(r.input(1, run.id).await.unwrap().text, "hello");
    let lease = r.claim(1, run.id).await.unwrap();
    assert!(r.claim(1, run.id).await.is_err());
    assert!(r.heartbeat(&lease).await.unwrap());
    assert!(
        r.checkpoint(
            &RunLease {
                run_id: run.id,
                token: Uuid::new_v4()
            },
            "bad",
            ""
        )
        .await
        .is_err()
    );
    r.checkpoint(&lease, "answer", "reason").await.unwrap();
    sqlx::query("INSERT INTO notes(id,accountId,isRecycle) VALUES(1,1,0),(2,2,0),(3,1,1)")
        .execute(&r.pool)
        .await
        .unwrap();
    r.set_sources(
        &lease,
        (1..=3)
            .map(|note_id| ConversationSource {
                note_id,
                chunk_index: 0,
                citation: format!("[{note_id}]"),
                content: "source".into(),
                distance: 0.1,
            })
            .collect(),
    )
    .await
    .unwrap();
    let page = r.messages(1, c.id, None, 1).await.unwrap();
    let tail = r.messages(1, c.id, page.next_cursor, 1).await.unwrap();
    assert_eq!(tail.items[0].sources.len(), 1);
    assert_eq!(tail.items[0].content, "answer");
    sqlx::query("DELETE FROM notes WHERE id=1")
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(
        r.messages(1, c.id, Some("1".into()), 5)
            .await
            .unwrap()
            .items[0]
            .sources
            .is_empty()
    );
    r.cancel(1, run.id).await.unwrap();
    assert!(!r.heartbeat(&lease).await.unwrap());
    assert!(r.checkpoint(&lease, "late", "").await.is_err());
    let version = r.get(1, c.id).await.unwrap().version;
    r.delete(1, c.id, version).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ai_runs")
            .fetch_one(&r.pool)
            .await
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn admission_race_global_cap_rollback_and_reaping() {
    let r = fixture().await;
    let c = r
        .create(1, ConversationMode::Chat, String::new())
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        r.create_run(1, c.id, input(0)),
        r.create_run(1, c.id, input(0))
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let run = a.or(b).unwrap();
    for _ in 0..3 {
        let c = r
            .create(1, ConversationMode::Chat, String::new())
            .await
            .unwrap();
        r.create_run(1, c.id, input(0)).await.unwrap();
    }
    let extra = r
        .create(1, ConversationMode::Chat, String::new())
        .await
        .unwrap();
    assert!(r.create_run(1, extra.id, input(0)).await.is_err());
    assert_eq!(r.get(1, extra.id).await.unwrap().version, 0);
    sqlx::query("UPDATE ai_runs SET expires_at=0 WHERE id=?1")
        .bind(run.id.to_string())
        .execute(&r.pool)
        .await
        .unwrap();
    assert_eq!(
        r.get_run(1, run.id).await.unwrap().status,
        RunStatus::Interrupted
    );
    let all = r.list(1, None, 2).await.unwrap();
    assert_eq!(all.items.len(), 2);
    let next = r.list(1, all.next_cursor, 50).await.unwrap();
    assert_eq!(next.items.len(), 3);
    let bad = input(0);
    sqlx::query("UPDATE config SET config=json_set(config,'$.definition.enabled',json('false')) WHERE key='p_ai.catalog.v1'").execute(&r.pool).await.unwrap();
    assert!(r.create_run(1, extra.id, bad).await.is_err());
    assert_eq!(r.get(1, extra.id).await.unwrap().version, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ai_messages WHERE conversation_id=?1")
            .bind(extra.id.to_string())
            .fetch_one(&r.pool)
            .await
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn checkpoint_bounds_terminal_status_and_message_capacity() {
    let r = fixture().await;
    let c = r
        .create(1, ConversationMode::Chat, "title".into())
        .await
        .unwrap();
    let run = r.create_run(1, c.id, input(0)).await.unwrap();
    let lease = r.claim(1, run.id).await.unwrap();
    assert!(matches!(
        r.checkpoint(&lease, &"a".repeat(4097), "").await,
        Err(AppError::InvalidInput(_))
    ));
    sqlx::query("UPDATE ai_messages SET content=?1 WHERE id=?2")
        .bind("é".repeat(524288))
        .bind(run.assistant_message_id.to_string())
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(matches!(
        r.checkpoint(&lease, "a", "").await,
        Err(AppError::InvalidInput(_))
    ));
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
    r.finish(
        &lease,
        RunOutcome {
            status: RunStatus::Completed,
            error: None,
            usage: Some(serde_json::json!({"tokens":1})),
            finish_reason: Some("stop".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        r.get_run(1, run.id).await.unwrap().status,
        RunStatus::Completed
    );
    assert!(!r.heartbeat(&lease).await.unwrap());
    sqlx::query("WITH RECURSIVE n(i) AS(VALUES(3) UNION ALL SELECT i+1 FROM n WHERE i<500) INSERT INTO ai_messages(id,conversation_id,sequence,role,run_id,status) SELECT 'fixture-'||i,?1,i,'user',?2,'completed' FROM n").bind(c.id.to_string()).bind(run.id.to_string()).execute(&r.pool).await.unwrap();
    assert!(matches!(
        r.create_run(1, c.id, input(1)).await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(r.get(1, c.id).await.unwrap().version, 1);
}
#[tokio::test]
async fn catalog_revision_selection_and_credentials_stay_private() {
    let r = fixture().await;
    let current = catalog::load(&r.pool).await.unwrap();
    let provider = current.definition.providers[0].id;
    assert!(current.has_api_key(provider));
    let saved = catalog::save(&r.pool, 1, current.definition.clone(), Default::default())
        .await
        .unwrap();
    assert_eq!(saved.revision, 2);
    assert!(catalog::load(&r.pool).await.unwrap().has_api_key(provider));
    assert!(matches!(
        catalog::save(&r.pool, 1, saved.clone(), Default::default()).await,
        Err(AppError::Conflict(_))
    ));
    let mut bad = saved;
    bad.models[0].budget.max_output_tokens = 999999;
    assert!(
        catalog::save(&r.pool, 2, bad, Default::default())
            .await
            .is_err()
    );
    assert_eq!(catalog::load(&r.pool).await.unwrap().definition.revision, 2);
    let c = r
        .create(1, ConversationMode::Chat, String::new())
        .await
        .unwrap();
    let mut i = input(0);
    i.model_id = Some(Uuid::new_v4());
    assert!(r.create_run(1, c.id, i).await.is_err());
    assert_eq!(r.get(1, c.id).await.unwrap().version, 0);
    let run = r.create_run(1, c.id, input(0)).await.unwrap();
    assert!(
        !serde_json::to_string(&run)
            .unwrap()
            .contains("fixture-secret")
    );
}
