use blinko_core::{
    application::attachment_order::{AttachmentOrder, AttachmentOrderRepository},
    domain::attachment::{AttachmentLocationUpdate, NewAttachment},
    ports::{
        attachments::AttachmentRepository,
        storage::{ObjectStorage, StorageKey, StoragePutOptions},
    },
};
use blinko_infra::{
    sqlite::{
        attachments::{SqliteAttachmentOrder, SqliteAttachmentRepository, relocation},
        database::SqliteDatabase,
    },
    storage::LocalStorage,
};
use bytes::Bytes;
async fn fixture() -> (sqlx::SqlitePool, SqliteAttachmentRepository) {
    let db = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    let pool = db.pool().clone();
    sqlx::query("INSERT INTO notes(id,\"accountId\",\"isShare\") VALUES(1,1,1),(2,1,0),(3,2,0)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO \"noteInternalShare\"(\"noteId\",\"accountId\",\"canEdit\") VALUES(1,2,1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    (pool.clone(), SqliteAttachmentRepository::new(pool))
}
fn input(path: &str, note: Option<i64>) -> NewAttachment {
    NewAttachment {
        name: "fixture".into(),
        path: path.into(),
        size: 3,
        attachment_type: "file".into(),
        note_id: note,
        prefix_path: "root".into(),
        depth: Some(1),
        metadata: Some(serde_json::json!({"test":true})),
    }
}
#[tokio::test]
async fn lifecycle_memberships_share_order_and_transactional_cleanup() {
    let (pool, r) = fixture().await;
    assert!(
        r.create_owned(1, &input("/api/file/forbidden", Some(3)))
            .await
            .unwrap()
            .is_none()
    );
    let pending = r
        .create_pending_owned(1, &input("/api/file/a", Some(1)))
        .await
        .unwrap()
        .unwrap();
    assert!(r.find_owned(1, pending).await.unwrap().is_none());
    assert!(r.path_has_any_record("/api/file/a").await.unwrap());
    assert!(r.mark_ready_owned(2, pending, 3).await.unwrap().is_none());
    let a = r.mark_ready_owned(1, pending, 3).await.unwrap().unwrap();
    assert_eq!(a.metadata, Some(serde_json::json!({"test":true})));
    assert!(r.find_readable(2, a.id).await.unwrap().is_some());
    assert!(r.find_owned(2, a.id).await.unwrap().is_none());
    assert!(
        r.find_access_by_path(&a.path)
            .await
            .unwrap()
            .unwrap()
            .note_is_share
    );
    r.attach_paths_to_note(1, 2, &[format!("/api/v2/resources/{}/content", a.id)])
        .await
        .unwrap();
    assert_eq!(r.list_for_note(1, 2).await.unwrap()[0].id, a.id);
    let order = SqliteAttachmentOrder::new(pool.clone());
    let updates = [AttachmentOrder {
        path: a.path.clone(),
        sort_order: 8,
    }];
    assert!(order.reorder(1, &updates).await.is_err());
    order.reorder_for_note(2, 1, &updates).await.unwrap();
    assert_eq!(r.list_for_note(1, 1).await.unwrap()[0].sort_order, 8);
    assert_eq!(r.list_for_note(1, 2).await.unwrap()[0].sort_order, 0);
    assert!(
        r.attach_paths_to_note(1, 2, &[a.path.clone(), "/api/file/missing".into()])
            .await
            .is_err()
    );
    let b = r
        .create_pending_owned(1, &input("/api/file/b", None))
        .await
        .unwrap()
        .unwrap();
    assert!(
        r.mark_failed_and_enqueue_cleanup(1, b, "synthetic")
            .await
            .unwrap()
    );
    assert!(
        r.mark_failed_and_enqueue_cleanup(1, b, "synthetic")
            .await
            .unwrap()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        r.request_delete_many_owned(1, &[a.id, a.id], "delete")
            .await
            .unwrap(),
        1
    );
    assert!(r.find_readable(2, a.id).await.unwrap().is_none());
    assert_eq!(
        r.request_delete_many_owned(1, &[a.id], "delete")
            .await
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn real_local_relocation_alias_recovery_and_collision() {
    let (pool, r) = fixture().await;
    let dir = TestDirectory::new();
    let storage = LocalStorage::new(dir.path(), 1024);
    storage
        .put(
            &StorageKey::parse("a").unwrap(),
            Box::pin(futures_util::stream::once(async {
                Ok(Bytes::from_static(b"abc"))
            })),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    let a = r
        .create_owned(1, &input("/api/file/a", Some(1)))
        .await
        .unwrap()
        .unwrap();
    let update = AttachmentLocationUpdate {
        name: "moved".into(),
        path: "/api/file/b".into(),
        prefix_path: "root".into(),
        depth: Some(1),
    };
    let moved = r
        .relocate_owned(1, a.id, &update, &storage)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved.id, a.id);
    assert_eq!(moved.path, update.path);
    assert!(
        r.find_owned_by_path(1, "/api/file/a")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        !storage
            .exists(&StorageKey::parse("a").unwrap())
            .await
            .unwrap()
    );
    assert_eq!(
        relocation::recover(&pool, &storage, false).await.unwrap(),
        0
    );
    // Simulate crash after intent commit and before storage operation.
    sqlx::query("INSERT INTO file_operations(id,attachment_id,account_id,source_path,target_path,target_name,target_prefix,sha256,size) VALUES('recovery',?1,1,'/api/file/b','/api/file/c','recovered','root','ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',3)").bind(a.id).execute(&pool).await.unwrap();
    assert!(r.request_delete_owned(1, a.id, "fenced").await.is_err());
    assert_eq!(relocation::recover(&pool, &storage, true).await.unwrap(), 1);
    assert_eq!(
        relocation::recover(&pool, &storage, false).await.unwrap(),
        1
    );
    assert_eq!(
        r.find_owned(1, a.id).await.unwrap().unwrap().path,
        "/api/file/c"
    );
    assert_eq!(
        relocation::recover(&pool, &storage, false).await.unwrap(),
        0
    );
    assert!(r.path_has_any_record("/api/file/a").await.unwrap());
}

struct TestDirectory(std::path::PathBuf);
impl TestDirectory {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("blinko-attachment-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
