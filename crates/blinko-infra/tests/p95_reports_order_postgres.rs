use blinko_core::application::attachment_order::{
    AttachmentOrder, AttachmentOrderRepository, AttachmentOrderService,
};
use blinko_infra::{
    attachment_order::PostgresAttachmentOrder, config::AppConfig, postgres::Database,
};
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn attachment_order_atomic_ownership_shared_permissions_and_filename_scope() {
    let mut config = AppConfig::for_test(std::env::var("TEST_DATABASE_URL").unwrap());
    config.database_max_connections = 4;
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    let p = db.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name) VALUES ('order-owner') RETURNING id")
            .fetch_one(p)
            .await
            .unwrap();
    let reader: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name) VALUES ('order-reader') RETURNING id")
            .fetch_one(p)
            .await
            .unwrap();
    let note: i32 = sqlx::query_scalar(
        r#"INSERT INTO notes("accountId",content) VALUES ($1,'order') RETURNING id"#,
    )
    .bind(owner)
    .fetch_one(p)
    .await
    .unwrap();
    let private: i32 = sqlx::query_scalar(
        r#"INSERT INTO notes("accountId",content) VALUES ($1,'private') RETURNING id"#,
    )
    .bind(reader)
    .fetch_one(p)
    .await
    .unwrap();
    sqlx::query(r#"INSERT INTO attachments(name,path,"noteId","accountId","sortOrder") VALUES ('same.txt','/api/file/a',$1,$3,9),('same.txt','/api/file/b',$1,$3,8),('same.txt','/api/file/private',$2,$4,7),('loose.txt','/api/file/loose',NULL,$3,6)"#).bind(note).bind(private).bind(owner).bind(reader).execute(p).await.unwrap();
    let repo = PostgresAttachmentOrder::new(p.clone());
    let service = AttachmentOrderService::new(Arc::new(repo.clone()));
    let order = |path: &str, n| AttachmentOrder {
        path: path.into(),
        sort_order: n,
    };
    assert!(
        service
            .reorder(
                i64::from(owner),
                &[order("/api/file/a", 0), order("/api/file/private", 1)]
            )
            .await
            .is_err()
    );
    let before: i32 =
        sqlx::query_scalar(r#"SELECT "sortOrder" FROM attachments WHERE path='/api/file/a'"#)
            .fetch_one(p)
            .await
            .unwrap();
    assert_eq!(before, 9);
    service
        .reorder(
            i64::from(owner),
            &[
                order("/api/file/a", 1),
                order("/api/file/b", 0),
                order("/api/file/loose", 2),
            ],
        )
        .await
        .unwrap();
    let unrelated: i32 =
        sqlx::query_scalar(r#"SELECT "sortOrder" FROM attachments WHERE path='/api/file/private'"#)
            .fetch_one(p)
            .await
            .unwrap();
    assert_eq!(unrelated, 7);
    assert!(
        service
            .reorder(i64::from(reader), &[order("/api/file/a", 4)])
            .await
            .is_err()
    );
    sqlx::query(
        r#"INSERT INTO "noteInternalShare"("noteId","accountId","canEdit") VALUES ($1,$2,false)"#,
    )
    .bind(note)
    .bind(reader)
    .execute(p)
    .await
    .unwrap();
    assert!(
        service
            .reorder(i64::from(reader), &[order("/api/file/a", 4)])
            .await
            .is_err()
    );
    sqlx::query(
        r#"UPDATE "noteInternalShare" SET "canEdit"=true WHERE "noteId"=$1 AND "accountId"=$2"#,
    )
    .bind(note)
    .bind(reader)
    .execute(p)
    .await
    .unwrap();
    service
        .reorder(i64::from(reader), &[order("/api/file/a", 4)])
        .await
        .unwrap();
    assert!(
        service
            .reorder(i64::from(reader), &[order("/api/file/loose", 4)])
            .await
            .is_err()
    );
    assert!(
        service
            .reorder(i64::from(owner), &[order("/api/file/missing", 1)])
            .await
            .is_err()
    );
    assert!(
        service
            .reorder(
                i64::from(owner),
                &[order("/api/file/a", 0), order("/api/file/a", 1)]
            )
            .await
            .is_err()
    );
    sqlx::query(r#"INSERT INTO attachments(name,path,"accountId") VALUES ('duplicate.txt','/api/file/a',$1)"#).bind(owner).execute(p).await.unwrap();
    assert!(
        repo.reorder(i64::from(owner), &[order("/api/file/a", 2)])
            .await
            .is_err()
    );
    // A save holds the note before locking attachments. Reorder must wait for
    // that note without taking the attachment lock and creating a cycle.
    let mut save = p.begin().await.unwrap();
    sqlx::query("SELECT id FROM notes WHERE id=$1 FOR UPDATE")
        .bind(note)
        .execute(&mut *save)
        .await
        .unwrap();
    let concurrent_repo = repo.clone();
    let mut reorder = tokio::spawn(async move {
        concurrent_repo
            .reorder(
                i64::from(owner),
                &[AttachmentOrder {
                    path: "/api/file/b".into(),
                    sort_order: 2,
                }],
            )
            .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut reorder)
            .await
            .is_err()
    );
    let mut probe = p.begin().await.unwrap();
    sqlx::query("SELECT id FROM attachments WHERE path='/api/file/b' FOR UPDATE NOWAIT")
        .execute(&mut *probe)
        .await
        .expect("waiting reorder must not hold attachment locks");
    probe.rollback().await.unwrap();
    save.commit().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), reorder)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
