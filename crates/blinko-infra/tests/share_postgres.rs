use std::sync::Arc;

use blinko_core::{
    AppError,
    application::{notes::NoteService, share::ShareService},
    domain::{
        note::{NewNote, NotePatch},
        share::{PublicShareDetailError, PublicShareListQuery, ShareNoteRequest},
    },
};
use blinko_infra::{
    config::AppConfig, notes::PostgresNoteRepository, postgres::Database,
    share::PostgresShareRepository,
};

const OWNER: &str = "p3-share-owner";
const OTHER: &str = "p3-share-other";

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn public_share_password_expiry_cancel_and_list_match_frozen_behavior() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");
    cleanup(database.pool()).await;

    let owner_id = insert_account(database.pool(), OWNER).await;
    let other_id = insert_account(database.pool(), OTHER).await;
    let notes = NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    )));
    let shares = ShareService::new(Arc::new(PostgresShareRepository::new(
        database.pool().clone(),
    )));

    let protected = notes
        .create(
            owner_id,
            &NewNote {
                content: "protected share".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create protected");
    let public = notes
        .create(
            owner_id,
            &NewNote {
                content: "Public Keyword".to_owned(),
                is_top: true,
                ..NewNote::default()
            },
        )
        .await
        .expect("create public");
    let expired = notes
        .create(
            owner_id,
            &NewNote {
                content: "expired public".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create expired");
    let recycled = notes
        .create(
            owner_id,
            &NewNote {
                content: "recycled public".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create recycled");

    let protected_shared = shares
        .share_note(
            owner_id,
            protected.id,
            &ShareNoteRequest {
                password: Some("123456".to_owned()),
                expire_at: Some("2099-01-01T00:00:00.000Z".to_owned()),
                ..ShareNoteRequest::default()
            },
        )
        .await
        .expect("share protected");
    let share_url = protected_shared
        .share_encrypted_url
        .clone()
        .expect("share url");
    assert_eq!(share_url.len(), 8);
    assert!(
        share_url
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
    );

    let preserved = shares
        .share_note(owner_id, protected.id, &ShareNoteRequest::default())
        .await
        .expect("reshare protected");
    assert_eq!(
        preserved.share_encrypted_url.as_deref(),
        Some(share_url.as_str())
    );
    assert_eq!(preserved.share_password, "123456");
    assert!(preserved.share_expiry_millis.is_some());

    let required = shares
        .public_detail(&share_url, None)
        .await
        .expect("password required");
    assert!(required.has_password);
    assert!(required.data.is_none());
    assert_eq!(required.error, None);

    let wrong = shares.public_detail(&share_url, Some("000000")).await;
    assert!(matches!(wrong, Err(AppError::Internal(message)) if message == "Password error"));

    let valid = shares
        .public_detail(&share_url, Some("123456"))
        .await
        .expect("valid protected share");
    assert!(valid.has_password);
    assert_eq!(valid.data.expect("shared data").note.id, protected.id);

    let other_share = shares
        .share_note(other_id, protected.id, &ShareNoteRequest::default())
        .await;
    assert!(matches!(other_share, Err(AppError::NotFound(_))));

    let public_shared = shares
        .share_note(
            owner_id,
            public.id,
            &ShareNoteRequest {
                password: Some(String::new()),
                ..ShareNoteRequest::default()
            },
        )
        .await
        .expect("share public");
    assert!(public_shared.is_share);

    let expired_shared = shares
        .share_note(
            owner_id,
            expired.id,
            &ShareNoteRequest {
                password: Some(String::new()),
                expire_at: Some("2000-01-01T00:00:00.000Z".to_owned()),
                ..ShareNoteRequest::default()
            },
        )
        .await
        .expect("share expired");
    let expired_url = expired_shared.share_encrypted_url.expect("expired url");
    let expired_detail = shares
        .public_detail(&expired_url, None)
        .await
        .expect("expired detail");
    assert_eq!(expired_detail.error, Some(PublicShareDetailError::Expired));
    assert!(!expired_detail.has_password);
    assert!(expired_detail.data.is_none());

    shares
        .share_note(
            owner_id,
            recycled.id,
            &ShareNoteRequest {
                password: Some(String::new()),
                ..ShareNoteRequest::default()
            },
        )
        .await
        .expect("share recycled");
    notes
        .update(
            owner_id,
            recycled.id,
            &NotePatch {
                is_recycle: Some(true),
                ..NotePatch::default()
            },
        )
        .await
        .expect("recycle shared note");

    let public_list = shares
        .public_list(&PublicShareListQuery::default())
        .await
        .expect("public list");
    let ids = public_list
        .iter()
        .map(|shared| shared.note.id)
        .collect::<Vec<_>>();
    assert!(ids.contains(&public.id));
    assert!(ids.contains(&recycled.id));
    assert!(!ids.contains(&protected.id));
    assert!(!ids.contains(&expired.id));

    let searched = shares
        .public_list(&PublicShareListQuery {
            search_text: "keyword".to_owned(),
            ..PublicShareListQuery::default()
        })
        .await
        .expect("public search");
    assert_eq!(
        searched
            .iter()
            .map(|shared| shared.note.id)
            .collect::<Vec<_>>(),
        vec![public.id]
    );

    sqlx::query(
        r#"UPDATE "notes"
           SET "shareMaxView" = 1, "shareViewCount" = 1
           WHERE "id" = $1"#,
    )
    .bind(i32::try_from(public.id).expect("note id"))
    .execute(database.pool())
    .await
    .expect("set view fields");
    let public_url = public_shared.share_encrypted_url.expect("public url");
    let before: i32 = sqlx::query_scalar(r#"SELECT "shareViewCount" FROM "notes" WHERE "id" = $1"#)
        .bind(i32::try_from(public.id).expect("note id"))
        .fetch_one(database.pool())
        .await
        .expect("view count before");
    let public_detail = shares
        .public_detail(&public_url, None)
        .await
        .expect("public detail ignores view limit");
    assert!(public_detail.data.is_some());
    let after: i32 = sqlx::query_scalar(r#"SELECT "shareViewCount" FROM "notes" WHERE "id" = $1"#)
        .bind(i32::try_from(public.id).expect("note id"))
        .fetch_one(database.pool())
        .await
        .expect("view count after");
    assert_eq!(before, after);

    let cancelled = shares
        .share_note(
            owner_id,
            protected.id,
            &ShareNoteRequest {
                is_cancel: true,
                ..ShareNoteRequest::default()
            },
        )
        .await
        .expect("cancel share");
    assert!(!cancelled.is_share);
    assert_eq!(cancelled.share_password, "");
    assert_eq!(cancelled.share_encrypted_url, None);
    assert_eq!(cancelled.share_expiry_millis, None);

    let missing = shares
        .public_detail(&share_url, Some("123456"))
        .await
        .expect("cancelled share missing");
    assert!(!missing.has_password);
    assert!(missing.data.is_none());

    cleanup(database.pool()).await;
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
            .expect("query share accounts");
    if ids.is_empty() {
        return;
    }

    sqlx::query(r#"DELETE FROM "attachments" WHERE "accountId" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup attachments");
    sqlx::query(
        r#"DELETE FROM "tagsToNote"
           WHERE "noteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#,
    )
    .bind(&ids)
    .execute(pool)
    .await
    .expect("cleanup tag relations");
    sqlx::query(r#"DELETE FROM "tag" WHERE "accountId" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup tags");
    sqlx::query(r#"DELETE FROM "comments" WHERE "noteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup comments");
    sqlx::query(r#"DELETE FROM "noteReference" WHERE "fromNoteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1)) OR "toNoteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup references");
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
