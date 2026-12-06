use blinko_core::{
    application::notes::NoteService,
    domain::note::{NewNote, NotePatch},
};
use blinko_infra::{config::AppConfig, notes::PostgresNoteRepository, postgres::Database};
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL/pgvector"]
async fn batch_updates_and_deletes_are_all_or_nothing() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let id: i32 = sqlx::query_scalar(
        r#"INSERT INTO "accounts"("name") VALUES('batch-owner') RETURNING "id""#,
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    let owner = i64::from(id);
    let svc = NoteService::new(Arc::new(PostgresNoteRepository::new(db.pool().clone())));
    let a = svc
        .create(
            owner,
            &NewNote {
                content: "甲 #中文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let b = svc
        .create(
            owner,
            &NewNote {
                content: "乙".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        svc.update_many(
            owner,
            &[
                (
                    a.id,
                    NotePatch {
                        content: Some("错误".into()),
                        ..Default::default()
                    }
                ),
                (999999, NotePatch::default())
            ],
            None
        )
        .await
        .is_err()
    );
    assert_eq!(svc.detail(owner, a.id).await.unwrap().content, "甲 #中文");
    svc.update_many(
        owner,
        &[
            (
                a.id,
                NotePatch {
                    is_archived: Some(true),
                    ..Default::default()
                },
            ),
            (
                b.id,
                NotePatch {
                    is_archived: Some(true),
                    ..Default::default()
                },
            ),
        ],
        Some("批量"),
    )
    .await
    .unwrap();
    let changed = svc.detail(owner, a.id).await.unwrap();
    assert!(changed.is_archived);
    assert!(changed.content.contains("#批量"));
    let total: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM "noteHistory" WHERE "noteId"=$1"#)
        .bind(a.id as i32)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert!(svc.delete_many(owner, &[a.id, 999999]).await.is_err());
    assert!(svc.detail(owner, a.id).await.is_ok());
    assert_eq!(svc.delete_many(owner, &[a.id, b.id]).await.unwrap(), 2);
    assert!(svc.detail(owner, a.id).await.is_err());
}
