use blinko_core::{
    application::attachment_order::{AttachmentOrder, AttachmentOrderRepository},
    ports::{attachments::AttachmentRepository, share::ShareRepository},
};
use blinko_infra::{
    attachments::PostgresAttachmentRepository, config::AppConfig, postgres::Database,
    share::PostgresShareRepository,
};

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn same_resource_remains_readable_from_both_notes_and_live_shares() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("multi-{}", uuid::Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let viewer: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("viewer-{}", uuid::Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let mut notes = vec![];
    for _ in 0..2 {
        let key = uuid::Uuid::new_v4().to_string();
        let note:i32=sqlx::query_scalar(r#"INSERT INTO notes(content,"accountId","isShare","shareEncryptedUrl") VALUES('stable',$1,true,$2) RETURNING id"#).bind(owner).bind(&key).fetch_one(pool).await.unwrap();
        notes.push((note, key));
    }
    let attachment:i32=sqlx::query_scalar(r#"INSERT INTO attachments(name,path,size,type,"accountId","noteId","sortOrder") VALUES('file','/api/file/multi-test',4,'text/plain',$1,$2,7) RETURNING id"#).bind(owner).bind(notes[0].0).fetch_one(pool).await.unwrap();
    let repo = PostgresAttachmentRepository::new(pool.clone());
    let share = PostgresShareRepository::new(pool.clone());
    let stable = format!("/api/v2/resources/{attachment}/content");
    repo.attach_paths_to_note(owner.into(), notes[1].0.into(), &[stable])
        .await
        .unwrap();
    for (note, key) in &notes {
        assert_eq!(
            repo.list_for_note(owner.into(), (*note).into())
                .await
                .unwrap()[0]
                .id,
            i64::from(attachment)
        );
        assert!(
            share
                .public_access(key, None, Some(attachment.into()))
                .await
                .is_ok()
        );
        let ticket = share.public_admit(key, None, None).await.unwrap();
        assert!(
            share
                .public_session_access(key, &ticket, Some(attachment.into()))
                .await
                .is_ok()
        );
    }
    let legacy: Option<i32> = sqlx::query_scalar(r#"SELECT "noteId" FROM attachments WHERE id=$1"#)
        .bind(attachment)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(legacy, Some(notes[0].0));
    sqlx::query(r#"INSERT INTO "noteInternalShare"("noteId","accountId") VALUES($1,$2)"#)
        .bind(notes[1].0)
        .bind(viewer)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.find_readable(viewer.into(), attachment.into())
            .await
            .unwrap()
            .is_some()
    );
    sqlx::query(r#"DELETE FROM "noteInternalShare" WHERE "accountId"=$1"#)
        .bind(viewer)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.find_readable(viewer.into(), attachment.into())
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query(r#"UPDATE notes SET "isShare"=false WHERE id=$1"#)
        .bind(notes[1].0)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        share
            .public_access(&notes[1].1, None, Some(attachment.into()))
            .await
            .is_err()
    );
    assert!(
        share
            .public_access(&notes[0].1, None, Some(attachment.into()))
            .await
            .is_ok()
    );
    // Per-note ordering must never modify another membership or the historical column.
    let ordering = blinko_infra::attachment_order::PostgresAttachmentOrder::new(pool.clone());
    ordering
        .reorder_for_note(
            owner.into(),
            notes[1].0.into(),
            &[AttachmentOrder {
                path: "/api/file/multi-test".into(),
                sort_order: 2,
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        repo.list_for_note(owner.into(), notes[0].0.into())
            .await
            .unwrap()[0]
            .sort_order,
        7
    );
    assert_eq!(
        repo.list_for_note(owner.into(), notes[1].0.into())
            .await
            .unwrap()[0]
            .sort_order,
        2
    );

    use blinko_core::ports::notes::NoteRepository;
    assert!(
        ordering
            .reorder(
                owner.into(),
                &[AttachmentOrder {
                    path: "/api/file/multi-test".into(),
                    sort_order: 99
                }]
            )
            .await
            .is_err(),
        "legacy reorder must not silently choose a note for a shared resource"
    );
    let notes_repo = blinko_infra::notes::PostgresNoteRepository::new(pool.clone());
    assert!(
        notes_repo
            .delete_owned(owner.into(), notes[0].0.into())
            .await
            .unwrap()
    );
    assert!(
        repo.find_owned(owner.into(), attachment.into())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        repo.list_for_note(owner.into(), notes[1].0.into())
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        notes_repo
            .delete_owned(owner.into(), notes[1].0.into())
            .await
            .unwrap()
    );
    assert!(
        repo.find_owned(owner.into(), attachment.into())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn additive_membership_backfill_preserves_all_original_columns() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    let schema = format!("membership_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(&format!("CREATE SCHEMA {schema}; SET LOCAL search_path TO {schema}; CREATE TABLE notes(id integer primary key); CREATE TABLE attachments(id integer primary key, \"noteId\" integer, \"sortOrder\" integer, original jsonb); INSERT INTO notes VALUES(10); INSERT INTO attachments VALUES(20,10,7,'{{\"untouched\":true}}'),(21,NULL,3,'null');")).execute(&mut *tx).await.unwrap();
    let before: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT to_jsonb(a) FROM attachments a ORDER BY id")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    sqlx::raw_sql(include_str!("../migrations/0035_note_attachments.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    let after: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT to_jsonb(a) FROM attachments a ORDER BY id")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    assert_eq!(before, after);
    let links: Vec<(i32, i32, i32)> =
        sqlx::query_as("SELECT note_id,attachment_id,sort_order FROM note_attachments")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    assert_eq!(links, vec![(10, 20, 7)]);
    tx.rollback().await.unwrap();
}
