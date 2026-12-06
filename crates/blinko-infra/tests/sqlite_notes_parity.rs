use blinko_core::domain::note::{NewNote, NoteListQuery, NotePatch};
use blinko_infra::sqlite::database::SqliteDatabase;

async fn fixture() -> (SqliteDatabase, blinko_infra::backend::Repositories) {
    let db = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    sqlx::query("INSERT INTO accounts(id,name,password) VALUES(1,'one','hash'),(2,'two','hash')")
        .execute(db.pool())
        .await
        .unwrap();
    let p = db.repositories().await.unwrap();
    (db, p)
}
#[tokio::test]
async fn bulk_owner_guard_and_failure_are_atomic() {
    let (db, p) = fixture().await;
    let a = p
        .notes
        .create_owned(
            1,
            &NewNote {
                content: "first".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let b = p
        .notes
        .create_owned(
            2,
            &NewNote {
                content: "foreign".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(p.notes.trash_many_owned(1, &[a.id, b.id]).await.is_err());
    assert!(
        !p.notes
            .find_owned(1, a.id)
            .await
            .unwrap()
            .unwrap()
            .is_recycle
    );
    assert_eq!(p.notes.trash_many_owned(1, &[a.id]).await.unwrap(), 1);
    assert!(
        p.notes
            .find_owned(1, a.id)
            .await
            .unwrap()
            .unwrap()
            .is_recycle
    );
    assert_eq!(
        p.notes
            .update_many_owned(
                1,
                &[(
                    a.id,
                    NotePatch {
                        is_recycle: Some(false),
                        ..Default::default()
                    }
                )],
                Some("work/rust")
            )
            .await
            .unwrap(),
        1
    );
    assert!(
        p.notes
            .find_owned(1, a.id)
            .await
            .unwrap()
            .unwrap()
            .content
            .ends_with("#work/rust")
    );
    sqlx::query("CREATE TRIGGER reject_delete BEFORE DELETE ON notes BEGIN SELECT RAISE(ABORT,'injected');END").execute(db.pool()).await.unwrap();
    assert!(p.notes.delete_many_owned(1, &[a.id], false).await.is_err());
    assert!(p.notes.find_owned(1, a.id).await.unwrap().is_some());
    sqlx::query("DROP TRIGGER reject_delete")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(
        p.notes.delete_many_owned(1, &[a.id], false).await.unwrap(),
        1
    );
    assert!(p.notes.find_owned(2, b.id).await.unwrap().is_some());
}
#[tokio::test]
async fn filters_dates_literals_and_unicode_are_applied_before_pagination() {
    let (_, p) = fixture().await;
    for text in [
        "计划 - [ ] todo https://example.test #work",
        "plain 100%_\\文字 ÉCOLE🙂",
        "other",
    ] {
        p.notes
            .create_owned(
                1,
                &NewNote {
                    content: text.into(),
                    created_at_millis: Some(1704067200000),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    for (query, count) in [
        (
            NoteListQuery {
                without_tag: true,
                ..Default::default()
            },
            2,
        ),
        (
            NoteListQuery {
                with_link: true,
                ..Default::default()
            },
            1,
        ),
        (
            NoteListQuery {
                has_todo: true,
                ..Default::default()
            },
            1,
        ),
        (
            NoteListQuery {
                start_date: Some("2024-01-01".into()),
                end_date: Some("2024-01-02".into()),
                ..Default::default()
            },
            3,
        ),
        (
            NoteListQuery {
                search_text: Some("100%_\\".into()),
                size: 1,
                ..Default::default()
            },
            1,
        ),
        (
            NoteListQuery {
                search_text: Some("école🙂".into()),
                size: 1,
                ..Default::default()
            },
            1,
        ),
    ] {
        assert_eq!(p.notes.list_owned(1, &query).await.unwrap().len(), count);
    }
    assert!(
        p.notes
            .list_owned(
                1,
                &NoteListQuery {
                    start_date: Some("not-a-date".into()),
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
}
