use super::*;
use uuid::Uuid;
async fn setup() -> (Repository, i32) {
    let database = crate::sqlite::database::SqliteDatabase::open("sqlite::memory:")
        .await
        .unwrap();
    let pool = database.pool().clone();
    sqlx::query(
        "INSERT INTO accounts(id,name,password) VALUES(7,'seven','hash'),(8,'eight','hash')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let note:i32=sqlx::query_scalar("INSERT INTO notes(content,\"accountId\",metadata) VALUES('hello',7,'{\"user\":true}') RETURNING id").fetch_one(&pool).await.unwrap();
    (Repository::new(pool), note)
}
async fn ready(r: &Repository, n: i32) -> Suggestion {
    let s = r.generate(7, n, None).await.unwrap().suggestion.unwrap();
    sqlx::query("UPDATE ai_organization SET state='ready',result=? WHERE id=?")
        .bind(r#"{"tags":["work/rust"],"summary":"A summary."}"#)
        .bind(s.id.to_string())
        .execute(&r.pool)
        .await
        .unwrap();
    r.get(7, n).await.unwrap().suggestion.unwrap()
}
#[tokio::test]
async fn owner_recycle_and_settings_fences() {
    let (r, n) = setup().await;
    assert!(r.generate(8, n, None).await.is_err());
    let s = r.save_settings(7, Settings::default()).await.unwrap();
    assert_eq!(s.version, 2);
    assert!(r.save_settings(7, Settings::default()).await.is_err());
    sqlx::query("UPDATE notes SET \"isRecycle\"=1,revision=revision+1 WHERE id=?")
        .bind(n)
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(r.generate(7, n, None).await.is_err());
}
#[tokio::test]
async fn queued_is_idempotent_and_edited_input_is_stale() {
    let (r, n) = setup().await;
    let a = r.generate(7, n, None).await.unwrap().suggestion.unwrap();
    let b = r.generate(7, n, None).await.unwrap().suggestion.unwrap();
    assert_eq!(a.id, b.id);
    sqlx::query("UPDATE notes SET content='edited',revision=revision+1 WHERE id=?")
        .bind(n)
        .execute(&r.pool)
        .await
        .unwrap();
    assert_eq!(
        r.get(7, n).await.unwrap().suggestion.unwrap().state,
        "stale"
    );
}
#[tokio::test]
async fn apply_replay_preserves_metadata_and_summary() {
    let (r, n) = setup().await;
    let s = ready(&r, n).await;
    let cmd = ApplyRequest {
        version: s.version,
        tags: vec!["work/rust".into()],
        summary: true,
    };
    let v = r.apply(7, n, s.id, cmd.clone()).await.unwrap();
    assert_eq!(v.suggestion.unwrap().state, "applied");
    assert_eq!(v.summary.unwrap().content, "A summary.");
    r.apply(7, n, s.id, cmd.clone()).await.unwrap();
    let (content, metadata, revision): (String, String, i64) =
        sqlx::query_as("SELECT content,metadata,revision FROM notes WHERE id=?")
            .bind(n)
            .fetch_one(&r.pool)
            .await
            .unwrap();
    assert!(content.contains("#work/rust"));
    assert_eq!(metadata, r#"{"user":true}"#);
    assert_eq!(revision, 1);
    let tags: Vec<String> = sqlx::query_scalar("SELECT name FROM tag ORDER BY name")
        .fetch_all(&r.pool)
        .await
        .unwrap();
    assert_eq!(tags, vec!["rust", "work"]);
    assert!(
        r.apply(
            7,
            n,
            s.id,
            ApplyRequest {
                summary: false,
                ..cmd
            }
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn apply_edited_and_invalid_result_rolls_back() {
    let (r, n) = setup().await;
    let s = ready(&r, n).await;
    assert!(
        r.apply(
            7,
            n,
            s.id,
            ApplyRequest {
                version: s.version,
                tags: vec!["unoffered".into()],
                summary: true
            }
        )
        .await
        .is_err()
    );
    let content: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=?")
        .bind(n)
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(content, "hello");
    sqlx::query("UPDATE notes SET content='edited',revision=revision+1 WHERE id=?")
        .bind(n)
        .execute(&r.pool)
        .await
        .unwrap();
    assert!(
        r.apply(
            7,
            n,
            s.id,
            ApplyRequest {
                version: s.version,
                tags: vec![],
                summary: true
            }
        )
        .await
        .is_err()
    );
    assert!(
        r.apply(
            8,
            n,
            Uuid::new_v4(),
            ApplyRequest {
                version: 1,
                tags: vec![],
                summary: true
            }
        )
        .await
        .is_err()
    );
}
#[tokio::test]
async fn automatic_settings_invalidation() {
    let (r, n) = setup().await;
    let s = ready(&r, n).await;
    sqlx::query("UPDATE ai_organization SET origin='automatic' WHERE id=?")
        .bind(s.id.to_string())
        .execute(&r.pool)
        .await
        .unwrap();
    r.save_settings(7, Settings::default()).await.unwrap();
    assert_eq!(
        r.get(7, n).await.unwrap().suggestion.unwrap().state,
        "stale"
    );
}

#[tokio::test]
async fn apply_failure_rolls_back_note_tags_history_and_receipt() {
    let (r, n) = setup().await;
    let s = ready(&r, n).await;
    sqlx::query("CREATE TRIGGER organization_test_receipt_failure BEFORE UPDATE OF receipt ON ai_organization WHEN NEW.receipt IS NOT NULL BEGIN SELECT RAISE(ABORT,'injected receipt failure'); END").execute(&r.pool).await.unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM noteHistory")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert!(
        r.apply(
            7,
            n,
            s.id,
            ApplyRequest {
                version: s.version,
                tags: vec!["work/rust".into()],
                summary: true
            }
        )
        .await
        .is_err()
    );
    let (content, revision): (String, i64) =
        sqlx::query_as("SELECT content,revision FROM notes WHERE id=?")
            .bind(n)
            .fetch_one(&r.pool)
            .await
            .unwrap();
    assert_eq!(content, "hello");
    assert_eq!(revision, 0);
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM noteHistory")
        .fetch_one(&r.pool)
        .await
        .unwrap();
    assert_eq!(history, before);
    for table in ["tag", "ai_organization_summaries"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&r.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
    assert_eq!(
        r.get(7, n).await.unwrap().suggestion.unwrap().state,
        "ready"
    );
}
