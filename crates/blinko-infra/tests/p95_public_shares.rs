use blinko_core::{
    application::notes::NoteService, application::share::ShareService, domain::note::NewNote,
    domain::share::ShareNoteRequest,
};
use blinko_infra::{
    config::AppConfig, notes::PostgresNoteRepository, postgres::Database,
    share::PostgresShareRepository,
};
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn public_references_never_disclose_private_or_protected_notes() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let id:i32=sqlx::query_scalar(r#"INSERT INTO "accounts" ("name","nickname","role","updatedAt") VALUES ('p95-public','p95-public','user',now()) RETURNING "id""#).fetch_one(db.pool()).await.unwrap();
    let notes = NoteService::new(Arc::new(PostgresNoteRepository::new(db.pool().clone())));
    let shares = ShareService::new(Arc::new(PostgresShareRepository::new(db.pool().clone())));
    let public = notes
        .create(
            id.into(),
            &NewNote {
                content: "public".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let private = notes
        .create(
            id.into(),
            &NewNote {
                content: "PRIVATE SENTINEL".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO "noteReference" ("fromNoteId","toNoteId") VALUES ($1,$2)"#)
        .bind(public.id as i32)
        .bind(private.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    let shared = shares
        .share_note(id.into(), public.id, &ShareNoteRequest::default())
        .await
        .unwrap();
    let detail = shares
        .public_detail(shared.share_encrypted_url.as_deref().unwrap(), None)
        .await
        .unwrap()
        .data
        .unwrap();
    assert!(
        detail.references.references.is_empty(),
        "private reference content escaped public projection"
    );
    shares
        .share_note(
            id.into(),
            private.id,
            &ShareNoteRequest {
                password: Some("654321".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        shares
            .public_detail(shared.share_encrypted_url.as_deref().unwrap(), None)
            .await
            .unwrap()
            .data
            .unwrap()
            .references
            .references
            .is_empty()
    );

    let key = shared.share_encrypted_url.as_deref().unwrap();
    sqlx::query(r#"UPDATE "notes" SET "shareMaxView"=1,"shareViewCount"=0 WHERE "id"=$1"#)
        .bind(public.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        shares.public_admit(key, None, None),
        shares.public_admit(key, None, None)
    );
    assert_eq!(
        usize::from(a.is_ok()) + usize::from(b.is_ok()),
        1,
        "only one concurrent admission fits limit"
    );
    let ticket = a.or(b).unwrap();
    shares
        .public_session_comment(key, &ticket, "last allowed view comment", "Visitor", None)
        .await
        .unwrap();
    assert!(
        shares
            .public_session_access(key, &ticket, None)
            .await
            .is_ok(),
        "last admitted view must retain resources"
    );
    assert_eq!(
        shares.public_admit(key, None, Some(&ticket)).await.unwrap(),
        ticket,
        "retry does not consume another view"
    );
    let count: i32 = sqlx::query_scalar(r#"SELECT "shareViewCount" FROM "notes" WHERE "id"=$1"#)
        .bind(public.id as i32)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    sqlx::query(r#"UPDATE "notes" SET "sharePassword"='changed' WHERE "id"=$1"#)
        .bind(public.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        shares
            .public_session_access(key, &ticket, None)
            .await
            .is_err()
    );
    sqlx::query(r#"UPDATE "notes" SET "sharePassword"='',"shareMaxView"=NULL WHERE "id"=$1"#)
        .bind(public.id as i32)
        .execute(db.pool())
        .await
        .unwrap();

    assert!(
        shares
            .public_access(key, Some("wrong"), None)
            .await
            .is_err()
    );
    shares
        .public_guest_comment(key, None, "guest text", "Visitor", None)
        .await
        .unwrap();
    let row: (Option<i32>, String) =
        sqlx::query_as(r#"SELECT "accountId","guestName" FROM "comments" WHERE "noteId"=$1"#)
            .bind(public.id as i32)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(row, (None, "Visitor".into()));
    assert!(shares.public_access(key, None, Some(987654)).await.is_err());
    sqlx::query(r#"UPDATE "notes" SET "shareMaxView"=1,"shareViewCount"=1 WHERE "id"=$1"#)
        .bind(public.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(shares.public_access(key, None, None).await.is_err());
    assert!(
        shares
            .public_guest_comment(key, None, "blocked", "Visitor", None)
            .await
            .is_err()
    );
    sqlx::query(r#"UPDATE "notes" SET "shareMaxView"=NULL,"sharePassword"='123456' WHERE "id"=$1"#)
        .bind(public.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        shares
            .public_guest_comment(key, None, "blocked", "Visitor", None)
            .await
            .is_err()
    );
    shares
        .public_guest_comment(key, Some("123456"), "protected guest", "Visitor", None)
        .await
        .unwrap();
    sqlx::query(r#"UPDATE "notes" SET "shareExpiryDate"=now()-interval '1 hour' WHERE "id"=$1"#)
        .bind(public.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        shares
            .public_access(key, Some("123456"), None)
            .await
            .is_err()
    );
    assert!(
        shares
            .public_guest_comment(key, Some("123456"), "expired", "Visitor", None)
            .await
            .is_err()
    );
    shares
        .share_note(
            id.into(),
            public.id,
            &ShareNoteRequest {
                is_cancel: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        shares
            .public_access(key, Some("123456"), None)
            .await
            .is_err()
    );
    assert!(
        shares
            .public_guest_comment(key, Some("123456"), "blocked", "Visitor", None)
            .await
            .is_err()
    );
}
