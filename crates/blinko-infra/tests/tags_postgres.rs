use std::sync::Arc;

use blinko_core::{
    application::{notes::NoteService, tags::TagService},
    domain::note::NewNote,
};
use blinko_infra::{
    config::AppConfig, notes::PostgresNoteRepository, postgres::Database,
    tags::PostgresTagRepository,
};

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn tag_delete_flows_preserve_legacy_behavior() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    cleanup(database.pool()).await;
    let owner_id = insert_account(database.pool(), "p3-tags-owner").await;

    let notes = Arc::new(NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    ))));
    let tags = TagService::new(Arc::new(PostgresTagRepository::new(
        database.pool().clone(),
    )))
    .with_notes(notes.clone());

    let keep = notes
        .create(
            owner_id,
            &NewNote {
                content: "keep #alpha/beta".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create tagged note");

    let tag_rows = tags.list(owner_id).await.expect("list tags");
    let beta = tag_rows
        .iter()
        .find(|tag| tag.name == "beta")
        .expect("beta tag")
        .clone();

    tags.delete_only_tag(owner_id, beta.id)
        .await
        .expect("delete only tag");

    let keep_after = notes
        .detail(owner_id, keep.id)
        .await
        .expect("note after tag removal");
    assert_eq!(keep_after.content, "keep");
    assert!(!keep_after.is_recycle);
    // P8.5 routes tag-driven body edits through the same transactional history unit.
    assert_eq!(history_count(database.pool(), keep.id).await, 1);
    let historical: String =
        sqlx::query_scalar(r#"SELECT content FROM "noteHistory" WHERE "noteId"=$1"#)
            .bind(keep.id as i32)
            .fetch_one(database.pool())
            .await
            .unwrap();
    assert_eq!(historical, "keep #alpha/beta");

    let remaining_tags = tags.list(owner_id).await.expect("list remaining tags");
    assert!(remaining_tags.is_empty());

    let trash = notes
        .create(
            owner_id,
            &NewNote {
                content: "trash me #topic".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create second tagged note");

    let topic_id = tags
        .list(owner_id)
        .await
        .expect("list topic")
        .into_iter()
        .find(|tag| tag.name == "topic")
        .expect("topic tag")
        .id;

    tags.delete_tag_with_notes(owner_id, topic_id)
        .await
        .expect("delete tag with notes");

    let trashed = notes
        .detail(owner_id, trash.id)
        .await
        .expect("trashed note");
    assert!(trashed.is_recycle);
    assert_eq!(trashed.content, "trash me");

    cleanup(database.pool()).await;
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

async fn cleanup(pool: &sqlx::PgPool) {
    let ids: Vec<i32> = sqlx::query_scalar(
        r#"
        SELECT "id"
        FROM "accounts"
        WHERE "name" = 'p3-tags-owner'
        "#,
    )
    .fetch_all(pool)
    .await
    .expect("query cleanup accounts");

    if ids.is_empty() {
        return;
    }

    sqlx::query(
        r#"
        DELETE FROM "tagsToNote"
        WHERE "noteId" IN (
            SELECT "id" FROM "notes" WHERE "accountId" = ANY($1)
        )
        "#,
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
