use std::sync::Arc;

use blinko_core::{
    AppError,
    application::notes::NoteService,
    domain::note::{NewNote, NoteListQuery, NotePatch},
};
use blinko_infra::{config::AppConfig, notes::PostgresNoteRepository, postgres::Database};
use serde_json::{Value, json};

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn owned_notes_crud_listing_state_history_and_metadata_work() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    cleanup_accounts(database.pool()).await;

    let owner_id = insert_account(database.pool(), "p2-notes-owner").await;
    let other_id = insert_account(database.pool(), "p2-notes-other").await;

    let service = NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    )));

    let regular = service
        .create(
            owner_id,
            &NewNote {
                content: "regular".to_owned(),
                sort_order: 10,
                metadata: Some(json!({"source": "p2"})),
                ..NewNote::default()
            },
        )
        .await
        .expect("create regular");

    let top = service
        .create(
            owner_id,
            &NewNote {
                content: "top".to_owned(),
                is_top: true,
                sort_order: 99,
                ..NewNote::default()
            },
        )
        .await
        .expect("create top");

    let archived = service
        .create(
            owner_id,
            &NewNote {
                content: "archived".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create archived");

    let legacy_type = service
        .create(
            owner_id,
            &NewNote {
                content: "legacy-type".to_owned(),
                note_type: -1,
                ..NewNote::default()
            },
        )
        .await
        .expect("create legacy type note");
    assert_eq!(legacy_type.note_type, -1);

    service
        .update(
            owner_id,
            archived.id,
            &NotePatch {
                is_archived: Some(true),
                ..NotePatch::default()
            },
        )
        .await
        .expect("archive note");

    let default_list = service
        .list(owner_id, &NoteListQuery::default())
        .await
        .expect("default list");
    assert_eq!(
        default_list.iter().map(|note| note.id).collect::<Vec<_>>(),
        vec![top.id, legacy_type.id, regular.id]
    );

    let archived_list = service
        .list(
            owner_id,
            &NoteListQuery {
                is_archived: Some(true),
                ..NoteListQuery::default()
            },
        )
        .await
        .expect("archived list");
    assert_eq!(
        archived_list.iter().map(|note| note.id).collect::<Vec<_>>(),
        vec![archived.id]
    );

    let ownership_error = service.detail(other_id, regular.id).await;
    assert!(matches!(ownership_error, Err(AppError::NotFound(_))));

    let updated = service
        .update(
            owner_id,
            regular.id,
            &NotePatch {
                content: Some("regular-updated".to_owned()),
                is_top: Some(true),
                is_reviewed: Some(true),
                metadata: Some(json!({"phase": 2})),
                ..NotePatch::default()
            },
        )
        .await
        .expect("update note");
    assert_eq!(updated.content, "regular-updated");
    assert!(updated.is_top);
    assert!(updated.is_reviewed);
    assert_eq!(updated.metadata, Some(json!({"source": "p2", "phase": 2})));

    let first_history = load_history(database.pool(), regular.id)
        .await
        .expect("first history");
    assert_eq!(first_history.0, "regular");
    assert_eq!(first_history.1, 1);
    assert_eq!(
        first_history.2,
        json!({
            "type": 0,
            "isArchived": false,
            "isTop": false,
            "isShare": false,
            "isRecycle": false
        })
    );

    service
        .update(
            owner_id,
            regular.id,
            &NotePatch {
                metadata: Some(json!({"metadataOnly": true})),
                ..NotePatch::default()
            },
        )
        .await
        .expect("metadata-only update");
    assert_eq!(history_count(database.pool(), regular.id).await, 1);

    service
        .update(
            owner_id,
            legacy_type.id,
            &NotePatch {
                is_top: Some(true),
                ..NotePatch::default()
            },
        )
        .await
        .expect("legacy type sentinel-equivalent update");
    assert_eq!(
        service
            .detail(owner_id, legacy_type.id)
            .await
            .expect("legacy type detail")
            .note_type,
        -1
    );

    let trashed = service
        .trash(owner_id, regular.id)
        .await
        .expect("trash note");
    assert!(trashed.is_recycle);
    assert_eq!(history_count(database.pool(), regular.id).await, 1);

    let active = service
        .list(owner_id, &NoteListQuery::default())
        .await
        .expect("active after trash");
    assert_eq!(
        active.iter().map(|note| note.id).collect::<Vec<_>>(),
        vec![legacy_type.id, top.id]
    );

    let recycle = service
        .list(
            owner_id,
            &NoteListQuery {
                is_archived: None,
                is_recycle: true,
                ..NoteListQuery::default()
            },
        )
        .await
        .expect("recycle list");
    assert_eq!(
        recycle.iter().map(|note| note.id).collect::<Vec<_>>(),
        vec![regular.id]
    );

    let note_attachment_id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO "attachments"
            ("name", "path", "size", "type", "noteId", "accountId", "storageState", "updatedAt")
        VALUES ('note-delete.txt', '/api/file/note-delete.txt', 1, 'text/plain', $1, $2, 'ready', now())
        RETURNING "id"
        "#,
    )
    .bind(i32::try_from(regular.id).expect("note id"))
    .bind(i32::try_from(owner_id).expect("owner id"))
    .fetch_one(database.pool())
    .await
    .expect("insert note attachment");

    service
        .delete(owner_id, regular.id)
        .await
        .expect("hard delete");
    assert!(matches!(
        service.detail(owner_id, regular.id).await,
        Err(AppError::NotFound(_))
    ));
    assert_eq!(history_count(database.pool(), regular.id).await, 0);

    let pending: (String, Option<i32>) =
        sqlx::query_as(r#"SELECT "storageState", "noteId" FROM "attachments" WHERE "id" = $1"#)
            .bind(note_attachment_id)
            .fetch_one(database.pool())
            .await
            .expect("pending note attachment");
    assert_eq!(pending.0, "delete_pending");
    assert_eq!(pending.1, None);

    let note_delete_jobs: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM jobs
        WHERE kind = 'attachment.object_delete'
          AND payload->>'attachment_id' = $1
        "#,
    )
    .bind(note_attachment_id.to_string())
    .fetch_one(database.pool())
    .await
    .expect("note delete job count");
    assert_eq!(note_delete_jobs, 1);

    cleanup_accounts(database.pool()).await;
}

async fn load_history(pool: &sqlx::PgPool, note_id: i64) -> Option<(String, i32, Value)> {
    sqlx::query_as(
        r#"
        SELECT "content", "version", "metadata"
        FROM "noteHistory"
        WHERE "noteId" = $1
        ORDER BY "version" ASC
        LIMIT 1
        "#,
    )
    .bind(i32::try_from(note_id).expect("note id"))
    .fetch_optional(pool)
    .await
    .expect("load history")
}

async fn history_count(pool: &sqlx::PgPool, note_id: i64) -> i64 {
    sqlx::query_scalar(r#"SELECT COUNT(*) FROM "noteHistory" WHERE "noteId" = $1"#)
        .bind(i32::try_from(note_id).expect("note id"))
        .fetch_one(pool)
        .await
        .expect("history count")
}

async fn insert_account(pool: &sqlx::PgPool, name: &str) -> i64 {
    let id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO "accounts" ("name", "nickname", "role", "updatedAt")
        VALUES ($1, $1, 'user', now())
        RETURNING "id"
        "#,
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("insert account");

    i64::from(id)
}

async fn cleanup_accounts(pool: &sqlx::PgPool) {
    let ids: Vec<i32> = sqlx::query_scalar(
        r#"
        SELECT "id"
        FROM "accounts"
        WHERE "name" IN ('p2-notes-owner', 'p2-notes-other')
        "#,
    )
    .fetch_all(pool)
    .await
    .expect("query cleanup accounts");

    if !ids.is_empty() {
        let bigint_ids = ids.iter().map(|id| i64::from(*id)).collect::<Vec<_>>();
        sqlx::query(
            r#"DELETE FROM jobs
               WHERE kind IN ('attachment.object_delete', 'attachment.object_cleanup')
                 AND (payload->>'account_id')::BIGINT = ANY($1)"#,
        )
        .bind(&bigint_ids)
        .execute(pool)
        .await
        .expect("cleanup note attachment jobs");

        sqlx::query(r#"DELETE FROM "attachments" WHERE "accountId" = ANY($1)"#)
            .bind(&ids)
            .execute(pool)
            .await
            .expect("cleanup attachments");

        sqlx::query(r#"DELETE FROM "notes" WHERE "accountId" = ANY($1)"#)
            .bind(&ids)
            .execute(pool)
            .await
            .expect("cleanup notes");

        sqlx::query(r#"DELETE FROM "accounts" WHERE "id" = ANY($1)"#)
            .bind(&ids)
            .execute(pool)
            .await
            .expect("cleanup accounts");
    }
}
