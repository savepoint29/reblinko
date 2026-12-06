use blinko_core::domain::note::{NewNote, NotePatch, NoteRelations};
use blinko_infra::{
    backend::Repositories,
    sqlite::{database::SqliteDatabase, organization::Repository},
};

async fn fixture() -> (SqliteDatabase, Repositories) {
    let db = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    sqlx::query("INSERT INTO accounts(id,name,password) VALUES(1,'owner','hash')")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO ai_organization_settings(owner_id,automatic) VALUES(1,1)")
        .execute(db.pool())
        .await
        .unwrap();
    let ports = db.repositories().await.unwrap();
    (db, ports)
}
fn note(content: &str) -> NewNote {
    NewNote {
        content: content.into(),
        note_type: 0,
        is_share: false,
        is_top: false,
        metadata: None,
        sort_order: 0,
        created_at_millis: None,
        updated_at_millis: None,
    }
}
async fn counts(db: &SqliteDatabase) -> (i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM ai_organization),(SELECT count(*) FROM jobs WHERE kind='organization.generate')").fetch_one(db.pool()).await.unwrap()
}
#[tokio::test]
async fn managed_note_create_and_content_edit_enqueue_atomically() {
    let (db, p) = fixture().await;
    let before = chrono::Utc::now().timestamp_millis();
    let n = p
        .notes
        .create_with_relations(1, &note("original"), &NoteRelations::default())
        .await
        .unwrap();
    assert_eq!(counts(&db).await, (1, 1));
    let available: i64 =
        sqlx::query_scalar("SELECT available_at FROM jobs WHERE kind='organization.generate'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(
        available >= before + 10000 && available <= chrono::Utc::now().timestamp_millis() + 10000
    );
    p.notes
        .update_with_relations(
            1,
            n.id,
            &NotePatch {
                content: Some("changed".into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(counts(&db).await, (2, 2));
    let stale: i64 = sqlx::query_scalar("SELECT count(*) FROM ai_organization WHERE state='stale'")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(stale, 1);
}
#[tokio::test]
async fn metadata_same_text_restore_and_blank_do_not_enqueue() {
    let (db, p) = fixture().await;
    let n = p
        .notes
        .create_with_relations(1, &note("body"), &Default::default())
        .await
        .unwrap();
    for patch in [
        NotePatch {
            content: Some("body".into()),
            ..Default::default()
        },
        NotePatch {
            metadata: Some(serde_json::json!({"hello":1})),
            ..Default::default()
        },
        NotePatch {
            is_recycle: Some(true),
            ..Default::default()
        },
        NotePatch {
            is_recycle: Some(false),
            content: Some("restored".into()),
            ..Default::default()
        },
    ] {
        p.notes
            .update_with_relations(1, n.id, &patch, &Default::default())
            .await
            .unwrap();
    }
    assert_eq!(counts(&db).await, (1, 1));
    let state: String = sqlx::query_scalar("SELECT state FROM ai_organization")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(state, "stale");
    p.notes
        .create_with_relations(1, &note(" \n "), &Default::default())
        .await
        .unwrap();
    assert_eq!(counts(&db).await, (1, 1));
}
#[tokio::test]
async fn enqueue_failure_rolls_back_note_history_tags_and_job() {
    let (db, p) = fixture().await;
    sqlx::query("CREATE TRIGGER refuse_organization_job BEFORE INSERT ON jobs WHEN NEW.kind='organization.generate' BEGIN SELECT RAISE(ABORT,'injected failure'); END").execute(db.pool()).await.unwrap();
    assert!(
        p.notes
            .create_with_relations(1, &note("body #work"), &Default::default())
            .await
            .is_err()
    );
    for table in ["notes", "noteHistory", "tag", "ai_organization", "jobs"] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(db.pool())
                .await
                .unwrap(),
            0,
            "{table}"
        );
    }
}
#[tokio::test]
async fn organization_application_never_schedules_itself() {
    let (db, p) = fixture().await;
    let n = p
        .notes
        .create_with_relations(1, &note("body"), &Default::default())
        .await
        .unwrap();
    sqlx::query("UPDATE ai_organization SET state='ready',result='{\"tags\":[\"work\"],\"summary\":\"Summary.\"}'").execute(db.pool()).await.unwrap();
    let org = Repository::new(db.pool().clone());
    let s = org.get(1, n.id as i32).await.unwrap().suggestion.unwrap();
    org.apply(
        1,
        n.id as i32,
        s.id,
        blinko_infra::organization::ApplyRequest {
            version: s.version,
            tags: vec!["work".into()],
            summary: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(counts(&db).await, (1, 1));
}
