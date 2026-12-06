use std::sync::Arc;

use blinko_core::{
    application::notes::NoteService,
    domain::note::{NewNote, NoteListQuery},
};
use blinko_infra::{config::AppConfig, notes::PostgresNoteRepository, postgres::Database};

const OWNER: &str = "p3-search-owner";
const OTHER: &str = "p3-search-other";

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn postgres_search_matches_frozen_p3_4_semantics() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");
    cleanup(database.pool()).await;

    let owner_id = insert_account(database.pool(), OWNER).await;
    let other_id = insert_account(database.pool(), OTHER).await;
    let service = NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    )));

    let chinese = create(&service, owner_id, "今晚看星空", 0, false).await;
    let _foreign = create(&service, other_id, "星空 foreign", 0, false).await;
    let case_note = create(&service, owner_id, "alpha Case Match", 0, false).await;
    let link = create(&service, owner_id, "Visit HTTPS://example.com", 0, false).await;
    let todo = create(&service, owner_id, "* [x] finished", 0, false).await;
    let shared = create(&service, owner_id, "shared keyword", 0, true).await;
    let tagged = create(&service, owner_id, "tag target", 2, false).await;
    let untagged = create(&service, owner_id, "plain type two", 2, false).await;
    let attachment = create(&service, owner_id, "attachment host", 1, false).await;
    let date_in = create(&service, owner_id, "date target current", 0, false).await;
    let date_out = create(&service, owner_id, "date target old", 0, false).await;

    set_created_at(database.pool(), date_in.id, "2026-02-01T00:00:00Z").await;
    set_created_at(database.pool(), date_out.id, "2025-02-01T00:00:00Z").await;

    let owner_pg = i32::try_from(owner_id).expect("owner id");
    let tagged_pg = i32::try_from(tagged.id).expect("tagged note id");
    let attachment_pg = i32::try_from(attachment.id).expect("attachment note id");

    let tag_id: i32 = sqlx::query_scalar(
        r#"INSERT INTO "tag" ("name", "accountId", "updatedAt")
           VALUES ('search-tag', $1, now()) RETURNING "id""#,
    )
    .bind(owner_pg)
    .fetch_one(database.pool())
    .await
    .expect("insert tag");
    sqlx::query(r#"INSERT INTO "tagsToNote" ("noteId", "tagId") VALUES ($1, $2)"#)
        .bind(tagged_pg)
        .bind(tag_id)
        .execute(database.pool())
        .await
        .expect("insert tag relation");

    sqlx::query(
        r#"INSERT INTO "attachments"
           ("name", "path", "type", "noteId", "accountId", "updatedAt")
           VALUES ('报告.pdf', '/files/报告.pdf', 'application/pdf', $1, $2, now())"#,
    )
    .bind(attachment_pg)
    .bind(owner_pg)
    .execute(database.pool())
    .await
    .expect("insert attachment");

    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            search_text: Some("星".to_owned()),
            ..NoteListQuery::default()
        },
        &[chinese.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            search_text: Some("星空".to_owned()),
            ..NoteListQuery::default()
        },
        &[chinese.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            search_text: Some("ALPHA".to_owned()),
            ..NoteListQuery::default()
        },
        &[case_note.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            search_text: Some("报告".to_owned()),
            ..NoteListQuery::default()
        },
        &[attachment.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            with_file: true,
            note_type: Some(1),
            ..NoteListQuery::default()
        },
        &[attachment.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            tag_id: Some(i64::from(tag_id)),
            note_type: Some(2),
            ..NoteListQuery::default()
        },
        &[tagged.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            without_tag: true,
            note_type: Some(2),
            ..NoteListQuery::default()
        },
        &[untagged.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            is_share: Some(true),
            ..NoteListQuery::default()
        },
        &[shared.id],
    )
    .await;
    // Blinko ignores isShare once a non-empty searchText is supplied.
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            search_text: Some("shared keyword".to_owned()),
            is_share: Some(false),
            ..NoteListQuery::default()
        },
        &[shared.id],
    )
    .await;
    // withLink replaces the regular text search condition.
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            search_text: Some("never matches".to_owned()),
            with_link: true,
            ..NoteListQuery::default()
        },
        &[link.id],
    )
    .await;
    // hasTodo is applied after withLink upstream, so it wins when both are true.
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            with_link: true,
            has_todo: true,
            ..NoteListQuery::default()
        },
        &[todo.id],
    )
    .await;
    assert_ids(
        &service,
        owner_id,
        NoteListQuery {
            search_text: Some("date target".to_owned()),
            start_date: Some("2026-01-01T00:00:00Z".to_owned()),
            end_date: Some("2026-12-31T23:59:59Z".to_owned()),
            ..NoteListQuery::default()
        },
        &[date_in.id],
    )
    .await;

    // The fixture above already checked a ready primary-only association.
    // Now expose the same file through both paths on its primary note and
    // through the junction alone on a second note.
    let linked = create(&service, owner_id, "linked attachment", 1, false).await;
    sqlx::query(
        r#"INSERT INTO note_attachments (note_id, attachment_id)
           SELECT n.id, a.id FROM notes n CROSS JOIN attachments a
           WHERE n.id IN ($1, $2) AND a."noteId" = $1"#,
    )
    .bind(attachment_pg)
    .bind(i32::try_from(linked.id).unwrap())
    .execute(database.pool())
    .await
    .unwrap();
    let with_file = NoteListQuery {
        with_file: true,
        note_type: Some(1),
        time_order: blinko_core::domain::note::NoteTimeOrder::CreatedAt,
        ..NoteListQuery::default()
    };
    set_created_at(database.pool(), attachment.id, "2025-01-01T00:00:00Z").await;
    set_created_at(database.pool(), linked.id, "2025-01-02T00:00:00Z").await;
    assert_ids(
        &service,
        owner_id,
        with_file.clone(),
        &[linked.id, attachment.id],
    )
    .await;
    sqlx::query(r#"UPDATE attachments SET "storageState" = 'pending' WHERE "noteId" = $1"#)
        .bind(attachment_pg)
        .execute(database.pool())
        .await
        .unwrap();
    assert_ids(&service, owner_id, with_file, &[]).await;

    cleanup(database.pool()).await;
}

async fn create(
    service: &NoteService,
    account_id: i64,
    content: &str,
    note_type: i32,
    is_share: bool,
) -> blinko_core::domain::note::Note {
    service
        .create(
            account_id,
            &NewNote {
                content: content.to_owned(),
                note_type,
                is_share,
                ..NewNote::default()
            },
        )
        .await
        .expect("create search note")
}

async fn assert_ids(
    service: &NoteService,
    account_id: i64,
    query: NoteListQuery,
    expected: &[i64],
) {
    let actual = service
        .list(account_id, &query)
        .await
        .expect("search list")
        .into_iter()
        .map(|note| note.id)
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

async fn set_created_at(pool: &sqlx::PgPool, note_id: i64, value: &str) {
    sqlx::query(r#"UPDATE "notes" SET "createdAt" = $2::text::timestamptz WHERE "id" = $1"#)
        .bind(i32::try_from(note_id).expect("note id"))
        .bind(value)
        .execute(pool)
        .await
        .expect("set createdAt");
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
            .expect("query search accounts");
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
