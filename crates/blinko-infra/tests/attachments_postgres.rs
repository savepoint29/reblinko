use std::{path::PathBuf, sync::Arc};

use blinko_contract::jobs::{
    ATTACHMENT_OBJECT_CLEANUP_JOB, ATTACHMENT_OBJECT_DELETE_JOB, AttachmentObjectJobPayload,
};
use blinko_core::{
    AppError,
    application::{attachments::AttachmentService, notes::NoteService},
    domain::{attachment::AttachmentUpload, note::NewNote},
    ports::storage::{StorageKey, StorageStream},
};
use blinko_infra::{
    attachments::PostgresAttachmentRepository, config::AppConfig, notes::PostgresNoteRepository,
    postgres::Database, storage::LocalStorage,
};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use uuid::Uuid;

const OWNER: &str = "p4-attachment-owner";
const OTHER: &str = "p4-attachment-other";

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn attachment_upload_link_read_and_delete_roundtrip() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");
    cleanup(database.pool()).await;

    let root = temp_root();
    let owner_id = insert_account(database.pool(), OWNER).await;
    let other_id = insert_account(database.pool(), OTHER).await;
    let notes = NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    )));
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(database.pool().clone())),
        Arc::new(LocalStorage::new(&root, 1024 * 1024)),
    );

    let note = notes
        .create(
            owner_id,
            &NewNote {
                content: "resource note".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create note");

    let content = Bytes::from_static(b"resource bytes");
    let attachment = service
        .upload(
            owner_id,
            &AttachmentUpload {
                name: "挽救 计划.txt".to_owned(),
                attachment_type: "text/plain".to_owned(),
                note_id: None,
                expected_size: Some(u64::try_from(content.len()).unwrap()),
                metadata: None,
            },
            Box::pin(stream::iter(vec![Ok(content.clone())])) as StorageStream,
        )
        .await
        .expect("upload");
    assert_eq!(attachment.name, "挽救_计划.txt");
    assert!(attachment.path.starts_with("/api/file/uploads/"));
    assert_eq!(attachment.note_id, None);

    let linked = service
        .attach_paths(
            owner_id,
            note.id,
            &[format!("/api/v2/resources/{}/content", attachment.id)],
        )
        .await
        .expect("attach");
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].note_id, Some(note.id));

    let denied = service
        .attach_paths(other_id, note.id, std::slice::from_ref(&attachment.path))
        .await;
    assert!(matches!(denied, Err(AppError::NotFound(_))));

    let old_path = attachment.path.clone();
    let attachment = service
        .rename_file(owner_id, attachment.id, "renamed.txt")
        .await
        .expect("rename");
    assert_ne!(attachment.path, old_path);
    service
        .attach_paths(
            owner_id,
            note.id,
            &[format!("/api/v2/resources/{}/content", attachment.id)],
        )
        .await
        .expect("stable link after rename");

    let (metadata, object) = service
        .content(owner_id, attachment.id)
        .await
        .expect("content");
    assert_eq!(metadata.attachment_type, "text/plain");
    let mut body = object.body;
    let mut downloaded = Vec::new();
    while let Some(chunk) = body.next().await {
        downloaded.extend_from_slice(&chunk.expect("chunk"));
    }
    assert_eq!(downloaded, content);
    let (_, mut partial) = service
        .content_range(
            owner_id,
            attachment.id,
            Some(blinko_core::ports::storage::StorageRange {
                start: 2,
                end_inclusive: 5,
            }),
        )
        .await
        .unwrap();
    let mut range_bytes = Vec::new();
    while let Some(chunk) = partial.body.next().await {
        range_bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(range_bytes, &content[2..=5]);

    assert!(matches!(
        service.readable_metadata(other_id, attachment.id).await,
        Err(AppError::NotFound(_))
    ));
    sqlx::query(r#"INSERT INTO "noteInternalShare"("noteId","accountId") VALUES($1,$2)"#)
        .bind(note.id as i32)
        .bind(other_id as i32)
        .execute(database.pool())
        .await
        .expect("share");
    assert_eq!(
        service
            .readable_metadata(other_id, attachment.id)
            .await
            .unwrap()
            .id,
        attachment.id
    );
    sqlx::query(r#"DELETE FROM "noteInternalShare" WHERE "noteId"=$1"#)
        .bind(note.id as i32)
        .execute(database.pool())
        .await
        .unwrap();
    assert!(
        service
            .readable_metadata(other_id, attachment.id)
            .await
            .is_err()
    );

    let ready_state: String =
        sqlx::query_scalar(r#"SELECT "storageState" FROM "attachments" WHERE "id" = $1"#)
            .bind(i32::try_from(attachment.id).expect("attachment id"))
            .fetch_one(database.pool())
            .await
            .expect("ready state");
    assert_eq!(ready_state, "ready");
    sqlx::query(r#"UPDATE attachments SET "storageState"='pending' WHERE id=$1"#)
        .bind(attachment.id as i32)
        .execute(database.pool())
        .await
        .unwrap();
    assert!(
        service
            .attach_paths(
                owner_id,
                note.id,
                &[format!("/api/v2/resources/{}/content", attachment.id)]
            )
            .await
            .is_err()
    );
    assert!(
        service
            .readable_metadata(owner_id, attachment.id)
            .await
            .is_err()
    );
    sqlx::query(r#"UPDATE attachments SET "storageState"='ready' WHERE id=$1"#)
        .bind(attachment.id as i32)
        .execute(database.pool())
        .await
        .unwrap();

    service
        .delete(owner_id, attachment.id)
        .await
        .expect("delete attachment");
    assert!(matches!(
        service.metadata(owner_id, attachment.id).await,
        Err(AppError::NotFound(_))
    ));

    let delete_state: String =
        sqlx::query_scalar(r#"SELECT "storageState" FROM "attachments" WHERE "id" = $1"#)
            .bind(i32::try_from(attachment.id).expect("attachment id"))
            .fetch_one(database.pool())
            .await
            .expect("delete state");
    assert_eq!(delete_state, "delete_pending");
    assert!(
        root.join(attachment.path.trim_start_matches("/api/file/"))
            .exists()
    );

    let delete_job: (String, serde_json::Value, String) = sqlx::query_as(
        r#"
        SELECT kind, payload, state
        FROM jobs
        WHERE kind = $1
          AND payload->>'attachment_id' = $2
        ORDER BY id DESC
        LIMIT 1
        "#,
    )
    .bind(ATTACHMENT_OBJECT_DELETE_JOB)
    .bind(attachment.id.to_string())
    .fetch_one(database.pool())
    .await
    .expect("delete job");
    assert_eq!(delete_job.0, ATTACHMENT_OBJECT_DELETE_JOB);
    assert_eq!(delete_job.2, "pending");
    let delete_payload: AttachmentObjectJobPayload =
        serde_json::from_value(delete_job.1).expect("delete payload");
    assert_eq!(delete_payload.attachment_id, attachment.id);
    assert_eq!(delete_payload.path, attachment.path);

    let deleted_key =
        StorageKey::parse(attachment.path.trim_start_matches("/api/file/").to_owned())
            .expect("deleted storage key");
    assert!(matches!(
        service
            .legacy_content(&attachment.path, &deleted_key, Some(owner_id), None,)
            .await,
        Err(AppError::NotFound(_))
    ));

    let failing_service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(database.pool().clone())),
        Arc::new(LocalStorage::new(&root, 4)),
    );
    let failed = failing_service
        .upload(
            owner_id,
            &AttachmentUpload {
                name: "too-large.bin".to_owned(),
                attachment_type: "application/octet-stream".to_owned(),
                note_id: None,
                expected_size: Some(8),
                metadata: None,
            },
            Box::pin(stream::iter(vec![Ok(Bytes::from_static(b"12345678"))])) as StorageStream,
        )
        .await;
    assert!(matches!(failed, Err(AppError::InvalidInput(_))));

    let failed_row: (i32, String, String, Option<String>) = sqlx::query_as(
        r#"
        SELECT "id", "path", "storageState", "storageError"
        FROM "attachments"
        WHERE "accountId" = $1 AND "name" = 'too-large.bin'
        ORDER BY "id" DESC
        LIMIT 1
        "#,
    )
    .bind(i32::try_from(owner_id).expect("owner id"))
    .fetch_one(database.pool())
    .await
    .expect("failed attachment row");
    assert_eq!(failed_row.2, "failed");
    assert!(
        failed_row
            .3
            .as_deref()
            .is_some_and(|value| value.contains("upload failed"))
    );

    let cleanup_job: (String, serde_json::Value, String) = sqlx::query_as(
        r#"
        SELECT kind, payload, state
        FROM jobs
        WHERE kind = $1
          AND payload->>'attachment_id' = $2
        ORDER BY id DESC
        LIMIT 1
        "#,
    )
    .bind(ATTACHMENT_OBJECT_CLEANUP_JOB)
    .bind(failed_row.0.to_string())
    .fetch_one(database.pool())
    .await
    .expect("cleanup job");
    assert_eq!(cleanup_job.0, ATTACHMENT_OBJECT_CLEANUP_JOB);
    assert_eq!(cleanup_job.2, "pending");
    let cleanup_payload: AttachmentObjectJobPayload =
        serde_json::from_value(cleanup_job.1).expect("cleanup payload");
    assert_eq!(cleanup_payload.path, failed_row.1);

    cleanup(database.pool()).await;
    let _ = tokio::fs::remove_dir_all(&root).await;
}

fn temp_root() -> PathBuf {
    std::env::temp_dir().join(format!("blinko-p4-attachments-{}", Uuid::new_v4()))
}

async fn insert_account(pool: &sqlx::PgPool, name: &str) -> i64 {
    let id: i32 = sqlx::query_scalar(
        r#"INSERT INTO "accounts" ("name", "nickname", "role", "updatedAt")
           VALUES ($1, $1, 'user', now()) RETURNING "id""#,
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("insert account");
    i64::from(id)
}

async fn cleanup(pool: &sqlx::PgPool) {
    let ids: Vec<i32> =
        sqlx::query_scalar(r#"SELECT "id" FROM "accounts" WHERE "name" IN ($1, $2)"#)
            .bind(OWNER)
            .bind(OTHER)
            .fetch_all(pool)
            .await
            .expect("query accounts");
    if ids.is_empty() {
        return;
    }

    sqlx::query(
        r#"DELETE FROM jobs
           WHERE kind IN ('attachment.object_delete', 'attachment.object_cleanup')
             AND (payload->>'account_id')::BIGINT = ANY($1::BIGINT[])"#,
    )
    .bind(ids.iter().map(|id| i64::from(*id)).collect::<Vec<_>>())
    .execute(pool)
    .await
    .expect("cleanup attachment jobs");
    sqlx::query(r#"DELETE FROM "attachments" WHERE "accountId" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup attachments");
    sqlx::query(r#"DELETE FROM "noteReference" WHERE "fromNoteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1)) OR "toNoteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup references");
    sqlx::query(r#"DELETE FROM "comments" WHERE "noteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup comments");
    sqlx::query(r#"DELETE FROM "tagsToNote" WHERE "noteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup tag relations");
    sqlx::query(r#"DELETE FROM "tag" WHERE "accountId" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup tags");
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
