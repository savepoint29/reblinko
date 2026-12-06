use blinko_core::{
    domain::share::{PublicShareListQuery, ShareNoteRequest},
    ports::share::ShareRepository,
};
use blinko_infra::sqlite::{database::SqliteDatabase, share::SqliteShareRepository};
#[tokio::test]
async fn sessions_are_atomic_live_and_owner_checked() {
    let path = std::env::temp_dir().join(format!("blinko-share-{}.sqlite", uuid::Uuid::new_v4()));
    let db = SqliteDatabase::open(path.to_str().unwrap()).await.unwrap();
    let pool = db.pool();
    sqlx::query(
        "INSERT INTO accounts(id,name,password) VALUES(1,'owner','hash'),(2,'other','hash')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO notes(id,accountId,content,shareMaxView) VALUES(1,1,'public',1),(2,2,'private',NULL)").execute(pool).await.unwrap();
    let repo: std::sync::Arc<dyn ShareRepository> =
        std::sync::Arc::new(SqliteShareRepository::new(pool.clone()));
    let open = repo
        .share_owned(2, 2, &ShareNoteRequest::default())
        .await
        .unwrap()
        .unwrap();
    let open_key = open.share_encrypted_url.unwrap();
    repo.public_guest_comment(&open_key, None, "open", "guest", None)
        .await
        .unwrap();
    assert!(
        repo.public_guest_comment(&open_key, Some("wrong"), "bad", "guest", None)
            .await
            .is_err()
    );
    assert!(
        repo.share_owned(2, 1, &ShareNoteRequest::default())
            .await
            .unwrap()
            .is_none()
    );
    let note = repo
        .share_owned(
            1,
            1,
            &ShareNoteRequest {
                password: Some("secret".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    let key = note.share_encrypted_url.unwrap();
    assert!(repo.public_admit(&key, Some("wrong"), None).await.is_err());
    let (a, b) = tokio::join!(
        repo.public_admit(&key, Some("secret"), None),
        repo.public_admit(&key, Some("secret"), None)
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let ticket = a.or(b).unwrap();
    assert!(repo.public_admit(&key, None, Some(&ticket)).await.is_ok());
    assert!(
        repo.public_access(&key, Some("secret"), None)
            .await
            .is_err()
    );
    assert_eq!(
        repo.public_session_access(&key, &ticket, None)
            .await
            .unwrap(),
        (1, 1)
    );
    sqlx::query("INSERT INTO attachments(id,noteId,accountId,path) VALUES(1,1,1,'owned'),(2,1,2,'foreign'),(3,2,1,'unlinked')").execute(pool).await.unwrap();
    assert!(
        repo.public_session_access(&key, &ticket, Some(1))
            .await
            .is_ok()
    );
    assert!(
        repo.public_session_access(&key, &ticket, Some(2))
            .await
            .is_err()
    );
    assert!(
        repo.public_session_access(&key, &ticket, Some(3))
            .await
            .is_err()
    );
    sqlx::query("INSERT INTO note_attachments(note_id,attachment_id,sort_order) VALUES(1,3,0)")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.public_session_access(&key, &ticket, Some(3))
            .await
            .is_ok()
    );
    sqlx::query("DELETE FROM note_attachments WHERE note_id=1 AND attachment_id=3")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.public_session_access(&key, &ticket, Some(3))
            .await
            .is_err()
    );
    sqlx::query("UPDATE attachments SET storageState='pending' WHERE id=1")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.public_session_access(&key, &ticket, Some(1))
            .await
            .is_err()
    );
    repo.public_session_comment(&key, &ticket, "hello", "guest", None)
        .await
        .unwrap();
    let parent: i64 = sqlx::query_scalar("SELECT id FROM comments WHERE noteId=1 LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    repo.public_session_comment(&key, &ticket, "reply", "guest", Some(parent))
        .await
        .unwrap();
    assert!(
        repo.public_session_comment(&key, &ticket, "bad", "guest", Some(999))
            .await
            .is_err()
    );
    let detail = repo.public_session_detail(&key, &ticket).await.unwrap();
    assert_eq!(detail.data.unwrap().comment_count, 2);
    sqlx::query("UPDATE publicShareSession SET expiresAt=0 WHERE ticket=?")
        .bind(&ticket)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.public_session_access(&key, &ticket, None)
            .await
            .is_err()
    );
    sqlx::query("UPDATE notes SET shareMaxView=NULL WHERE id=1")
        .execute(pool)
        .await
        .unwrap();
    let ticket = repo.public_admit(&key, Some("secret"), None).await.unwrap();
    repo.share_owned(
        1,
        1,
        &ShareNoteRequest {
            password: Some("changed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        repo.public_session_access(&key, &ticket, None)
            .await
            .is_err()
    );
    let ticket = repo
        .public_admit(&key, Some("changed"), None)
        .await
        .unwrap();
    sqlx::query("UPDATE notes SET isRecycle=1,revision=revision+1 WHERE id=1")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.public_session_access(&key, &ticket, None)
            .await
            .is_err()
    );
    assert!(
        repo.public_list(&PublicShareListQuery::default())
            .await
            .unwrap()
            .iter()
            .all(|n| n.note.id != 1)
    );
    sqlx::query("UPDATE notes SET isRecycle=0,revision=revision+1,sharePassword='',shareExpiryDate=0 WHERE id=1").execute(pool).await.unwrap();
    assert!(repo.public_admit(&key, None, None).await.is_err());
    assert!(
        repo.public_detail(&key, None)
            .await
            .unwrap()
            .error
            .is_some()
    );
    repo.share_owned(
        1,
        1,
        &ShareNoteRequest {
            is_cancel: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(repo.public_detail(&key, None).await.unwrap().data.is_none());
    pool.close().await;
    let _ = std::fs::remove_file(path);
}
