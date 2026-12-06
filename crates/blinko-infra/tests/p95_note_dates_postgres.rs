use blinko_core::{
    AppError,
    application::notes::NoteService,
    domain::note::{NewNote, NotePatch},
};
use blinko_infra::{config::AppConfig, notes::PostgresNoteRepository, postgres::Database};
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL/pgvector"]
async fn explicit_dates_are_atomic_validated_and_owner_only() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar(
        r#"INSERT INTO "accounts"("name") VALUES('dates-owner') RETURNING "id""#,
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    let editor: i32 = sqlx::query_scalar(
        r#"INSERT INTO "accounts"("name") VALUES('dates-editor') RETURNING "id""#,
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    let svc = NoteService::new(Arc::new(PostgresNoteRepository::new(db.pool().clone())));
    let note = svc
        .create(
            owner.into(),
            &NewNote {
                content: "before".into(),
                created_at_millis: Some(1700000000123),
                updated_at_millis: Some(1700000000456),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(note.created_at_millis, 1700000000123);
    assert_eq!(note.updated_at_millis, 1700000000456);
    sqlx::query(
        r#"INSERT INTO "noteInternalShare"("noteId","accountId","canEdit") VALUES($1,$2,true)"#,
    )
    .bind(note.id as i32)
    .bind(editor)
    .execute(db.pool())
    .await
    .unwrap();
    let patch = NotePatch {
        content: Some("after #date".into()),
        created_at_millis: Some(1600000000123),
        updated_at_millis: Some(1600000000456),
        ..Default::default()
    };
    assert!(matches!(
        svc.update(editor.into(), note.id, &patch).await,
        Err(AppError::Forbidden(_))
    ));
    assert_eq!(
        svc.detail(owner.into(), note.id).await.unwrap().content,
        "before"
    );
    let changed = svc.update(owner.into(), note.id, &patch).await.unwrap();
    assert_eq!(changed.created_at_millis, 1600000000123);
    assert_eq!(changed.updated_at_millis, 1600000000456);
    let history: i64 =
        sqlx::query_scalar(r#"SELECT count(*) FROM "noteHistory" WHERE "noteId"=$1"#)
            .bind(note.id as i32)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(history, 1);
    assert!(matches!(
        svc.update(
            owner.into(),
            note.id,
            &NotePatch {
                updated_at_millis: Some(i64::MAX),
                content: Some("invalid".into()),
                ..Default::default()
            }
        )
        .await,
        Err(AppError::InvalidInput(_))
    ));
    assert_eq!(svc.detail(owner.into(), note.id).await.unwrap(), changed);
    let normal = svc
        .update(
            owner.into(),
            note.id,
            &NotePatch {
                content: Some("normal".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(normal.created_at_millis, changed.created_at_millis);
    assert!(normal.updated_at_millis > changed.updated_at_millis);
}
