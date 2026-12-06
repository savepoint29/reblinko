use blinko_core::{
    application::{note_products::NoteProductService, notes::NoteService},
    domain::note::{NewNote, NotePatch, NoteRelations},
};
use blinko_infra::{
    config::AppConfig, note_products::PostgresNoteProducts, notes::PostgresNoteRepository,
    postgres::Database,
};
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL/pgvector"]
async fn history_and_shared_read_edit_revocation_preserve_ownership() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").expect("fixture URL"),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let mut ids = vec![];
    for name in ["p95-owner", "p95-reader", "p95-editor"] {
        let id: i32 = sqlx::query_scalar(
            r#"INSERT INTO "accounts" ("name","role") VALUES ($1,'user') RETURNING "id""#,
        )
        .bind(name)
        .fetch_one(db.pool())
        .await
        .unwrap();
        ids.push(i64::from(id));
    }
    let notes = NoteService::new(Arc::new(PostgresNoteRepository::new(db.pool().clone())));
    let product = NoteProductService::new(Arc::new(PostgresNoteProducts::new(db.pool().clone())));
    let note = notes
        .create(
            ids[0],
            &NewNote {
                content: "原文".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    notes
        .update(
            ids[0],
            note.id,
            &NotePatch {
                content: Some("新文 #中文标签".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(product.tag_ids(ids[0], note.id).await.unwrap().len(), 1);
    assert!(product.tag_ids(ids[1], note.id).await.is_err());
    let h = product.history(ids[0], note.id, 1, 1).await.unwrap();
    assert_eq!(h.total, 1);
    assert_eq!(h.items[0].content, "原文");
    assert!(product.history(ids[1], note.id, 1, 1).await.is_err());
    product
        .share(ids[0], note.id, &[(ids[1], false), (ids[2], true)])
        .await
        .unwrap();
    assert_eq!(
        notes.detail(ids[1], note.id).await.unwrap().account_id,
        Some(ids[0])
    );
    assert!(
        notes
            .update(
                ids[1],
                note.id,
                &NotePatch {
                    content: Some("越权".into()),
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    assert!(
        notes
            .update(
                ids[2],
                note.id,
                &NotePatch {
                    is_recycle: Some(true),
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    notes
        .update(
            ids[2],
            note.id,
            &NotePatch {
                content: Some("共享编辑".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        notes.detail(ids[0], note.id).await.unwrap().content,
        "共享编辑"
    );
    let private = notes
        .create(
            ids[0],
            &NewNote {
                content: "private".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO attachments(name,path,"noteId","accountId") VALUES ('private.txt','/api/file/private-proof',$1,$2),('shared.txt','/api/file/shared-proof',$3,$2)"#)
        .bind(private.id as i32).bind(ids[0] as i32).bind(note.id as i32).execute(db.pool()).await.unwrap();
    assert!(
        notes
            .update_with_relations(
                ids[2],
                note.id,
                &NotePatch {
                    content: Some("must roll back".into()),
                    ..Default::default()
                },
                &NoteRelations {
                    attachment_paths: vec!["/api/file/private-proof".into()],
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    let still_private: i32 = sqlx::query_scalar(
        r#"SELECT "noteId" FROM attachments WHERE path='/api/file/private-proof'"#,
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(i64::from(still_private), private.id);
    assert_eq!(
        notes.detail(ids[0], note.id).await.unwrap().content,
        "共享编辑"
    );
    notes
        .update_with_relations(
            ids[2],
            note.id,
            &NotePatch::default(),
            &NoteRelations {
                attachment_paths: vec!["/api/file/shared-proof".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let comments = blinko_core::application::comments::CommentService::new(Arc::new(
        blinko_infra::comments::PostgresCommentRepository::new(db.pool().clone()),
    ));
    comments
        .create(
            Some(ids[1]),
            &blinko_core::domain::comment::NewComment {
                content: "共享评论".into(),
                note_id: note.id,
                parent_id: None,
                guest_name: None,
                guest_ip: None,
                guest_ua: None,
            },
        )
        .await
        .unwrap();
    let listed = comments
        .list(Some(ids[1]), note.id, 1, 10, true)
        .await
        .unwrap();
    assert_eq!(listed.items[0].account_id, Some(ids[1]));
    product.share(ids[0], note.id, &[]).await.unwrap();
    assert!(
        comments
            .list(Some(ids[1]), note.id, 1, 10, true)
            .await
            .is_err()
    );
    assert!(notes.detail(ids[2], note.id).await.is_err());
    assert!(
        notes
            .update(
                ids[2],
                note.id,
                &NotePatch {
                    content: Some("撤销后".into()),
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        product.history(ids[0], note.id, 1, 1).await.unwrap().total,
        2
    );
}
