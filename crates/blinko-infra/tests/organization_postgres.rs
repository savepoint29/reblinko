use blinko_core::{AppError, domain::organization::OrganizationResult};
use blinko_infra::{
    config::AppConfig,
    organization::{ApplyRequest, Repository, Settings},
    postgres::Database,
};
use uuid::Uuid;
async fn fixture() -> (Database, i32, i32) {
    let mut c = AppConfig::from_env().unwrap();
    c.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&c).await.unwrap();
    db.migrate().await.unwrap();
    blinko_infra::ai::config::initialize(db.pool())
        .await
        .unwrap();
    blinko_infra::ai::config::update(
        db.pool(),
        blinko_infra::ai::config::ProviderConfig {
            enabled: true,
            model: "fixture".into(),
            base_url: "http://127.0.0.1:9/v1".into(),
            ..Default::default()
        },
        None,
    )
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
    let n: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('original #manual',$1) RETURNING id",
    )
    .bind(a)
    .fetch_one(db.pool())
    .await
    .unwrap();
    (db, a, n)
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn defaults_debounce_rollback_and_suppression() {
    let (db, a, n) = fixture().await;
    let r = Repository::new(db.pool().clone());
    let mut s = r.settings(a).await.unwrap();
    assert!(!s.automatic);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ai_organization WHERE owner_id=$1")
            .bind(a)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        0
    );
    s.automatic = true;
    let s = r.save_settings(a, s).await.unwrap();
    assert!(matches!(
        r.save_settings(
            a,
            Settings {
                version: 1,
                ..s.clone()
            }
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    for text in ["second", "third"] {
        sqlx::query("UPDATE notes SET content=$2 WHERE id=$1")
            .bind(n)
            .bind(text)
            .execute(db.pool())
            .await
            .unwrap();
    }
    let v = r.get(a, n).await.unwrap();
    assert_eq!(v.suggestion.unwrap().state, "queued");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM ai_organization WHERE note_id=$1 AND state='queued'"
        )
        .bind(n)
        .fetch_one(db.pool())
        .await
        .unwrap(),
        1
    );
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query("UPDATE notes SET content='rollback' WHERE id=$1")
        .bind(n)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=$1")
            .bind(n)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "third"
    );
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query("SELECT set_config('blinko.organization_suppress','on',true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO notes(content,\"accountId\") VALUES('imported',$1)")
        .bind(a)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ai_organization WHERE owner_id=$1")
            .bind(a)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        2
    );
    let off = r
        .save_settings(
            a,
            Settings {
                automatic: false,
                ..s
            },
        )
        .await
        .unwrap();
    assert!(!off.automatic);
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "stale"
    );
}
async fn ready(
    r: &Repository,
    db: &Database,
    a: i32,
    n: i32,
) -> blinko_infra::organization::Suggestion {
    let v = r.generate(a, n, None).await.unwrap();
    let s = v.suggestion.unwrap();
    let result = serde_json::to_value(OrganizationResult {
        tags: vec!["rust".into()],
        summary: "summary".into(),
    })
    .unwrap();
    sqlx::query("UPDATE ai_organization SET state='ready',result=$2 WHERE id=$1")
        .bind(s.id)
        .bind(result)
        .execute(db.pool())
        .await
        .unwrap();
    r.get(a, n).await.unwrap().suggestion.unwrap()
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn explicit_atomic_application_receipt_and_staleness() {
    let (db, a, n) = fixture().await;
    let r = Repository::new(db.pool().clone());
    let s = ready(&r, &db, a, n).await;
    let cmd = ApplyRequest {
        version: s.version,
        tags: vec!["rust".into()],
        summary: true,
    };
    let applied = r.apply(a, n, s.id, cmd.clone()).await.unwrap();
    assert_eq!(applied.suggestion.unwrap().state, "applied");
    assert!(!applied.summary.unwrap().stale);
    r.apply(a, n, s.id, cmd.clone()).await.unwrap();
    assert!(matches!(
        r.apply(
            a,
            n,
            s.id,
            ApplyRequest {
                summary: false,
                ..cmd
            }
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=$1")
            .bind(n)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "original #manual\n\n#rust"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ai_organization WHERE note_id=$1")
            .bind(n)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        1
    );
    let s = ready(&r, &db, a, n).await;
    sqlx::query("UPDATE notes SET content='user newer' WHERE id=$1")
        .bind(n)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(matches!(
        r.apply(
            a,
            n,
            s.id,
            ApplyRequest {
                version: s.version,
                tags: vec!["rust".into()],
                summary: true
            }
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert!(r.get(a, n).await.unwrap().summary.unwrap().stale);
    assert!(r.get(a + 100000, n).await.is_err());
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn reject_and_recycle_do_not_apply() {
    let (db, a, n) = fixture().await;
    let r = Repository::new(db.pool().clone());
    let s = ready(&r, &db, a, n).await;
    r.reject(a, n, s.id, s.version).await.unwrap();
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "rejected"
    );
    let s = ready(&r, &db, a, n).await;
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(n)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        r.apply(
            a,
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
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn changed_tag_catalog_and_new_generation_invalidate_prior_suggestions() {
    let (db, a, n) = fixture().await;
    let r = Repository::new(db.pool().clone());
    let first = ready(&r, &db, a, n).await;
    let second = ready(&r, &db, a, n).await;
    assert!(
        r.apply(
            a,
            n,
            first.id,
            ApplyRequest {
                version: first.version,
                tags: vec![],
                summary: true
            }
        )
        .await
        .is_err()
    );
    sqlx::query("INSERT INTO tag(name,\"accountId\") VALUES('vocabulary',$1)")
        .bind(a)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM tag WHERE name='vocabulary' AND \"accountId\"=$1")
        .bind(a)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        r.apply(
            a,
            n,
            second.id,
            ApplyRequest {
                version: second.version,
                tags: vec![],
                summary: true
            }
        )
        .await
        .is_err()
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn apply_failure_rolls_back_note_history_tags_and_receipt() {
    let (db, a, n) = fixture().await;
    let r = Repository::new(db.pool().clone());
    let s = ready(&r, &db, a, n).await;
    sqlx::raw_sql("CREATE FUNCTION organization_test_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected fault'; END $$; CREATE TRIGGER organization_test_fault BEFORE INSERT ON ai_organization_summaries FOR EACH ROW EXECUTE FUNCTION organization_test_fault()").execute(db.pool()).await.unwrap();
    assert!(
        r.apply(
            a,
            n,
            s.id,
            ApplyRequest {
                version: s.version,
                tags: vec!["rust".into()],
                summary: true
            }
        )
        .await
        .is_err()
    );
    sqlx::raw_sql("DROP TRIGGER organization_test_fault ON ai_organization_summaries; DROP FUNCTION organization_test_fault()").execute(db.pool()).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=$1")
            .bind(n)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "original #manual"
    );
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "ready"
    );
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn review_restore_does_not_schedule_automatic_work() {
    use blinko_core::{domain::note::NotePatch, ports::notes::NoteRepository};
    let (db, a, n) = fixture().await;
    let r = Repository::new(db.pool().clone());
    let s = r.settings(a).await.unwrap();
    r.save_settings(
        a,
        Settings {
            automatic: true,
            ..s
        },
    )
    .await
    .unwrap();
    let notes = blinko_infra::notes::PostgresNoteRepository::new(db.pool().clone());
    notes
        .update_owned(
            i64::from(a),
            i64::from(n),
            &NotePatch {
                is_recycle: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    notes
        .update_owned(
            i64::from(a),
            i64::from(n),
            &NotePatch {
                is_recycle: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ai_organization WHERE note_id=$1")
            .bind(n)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        0,
        "restoring unchanged content must not send it to AI"
    );
    notes
        .update_owned(
            i64::from(a),
            i64::from(n),
            &NotePatch {
                content: Some("explicit new body".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "queued"
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn review_tag_gc_preserves_latest_and_unrelated_queued_targets() {
    use blinko_core::{
        domain::note::{NewNote, NotePatch},
        ports::notes::NoteRepository,
    };
    let (db, a, n) = fixture().await;
    let r = Repository::new(db.pool().clone());
    let s = r.settings(a).await.unwrap();
    r.save_settings(
        a,
        Settings {
            automatic: true,
            ..s
        },
    )
    .await
    .unwrap();
    r.generate(a, n, None).await.unwrap();
    let notes = blinko_infra::notes::PostgresNoteRepository::new(db.pool().clone());
    let created = notes
        .create_owned(
            i64::from(a),
            &NewNote {
                content: "old #last-use".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    notes
        .update_owned(
            i64::from(a),
            created.id,
            &NotePatch {
                content: Some("new body".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        r.get(a, created.id as i32)
            .await
            .unwrap()
            .suggestion
            .unwrap()
            .state,
        "queued",
        "ordinary tag GC must preserve work for the new body"
    );
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "queued"
    );
    let mut c = db.pool().acquire().await.unwrap();
    let provenance: Option<String> =
        sqlx::query_scalar("SELECT current_setting('blinko.organization_tag_gc',true)")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert!(provenance.as_deref() != Some("on"));
}
