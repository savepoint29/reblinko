use blinko_core::ports::storage::{ObjectStorage, StorageKey, StoragePutOptions};
use blinko_infra::{
    operations::backup::stage_remote_objects,
    storage::{LocalStorage, S3Storage, StorageRouter},
};
use bytes::Bytes;
use futures_util::stream;
use std::{collections::BTreeMap, sync::Arc};
#[tokio::test]
async fn remote_backup_contains_real_bytes_and_rejects_missing_regular_objects() {
    let root = std::env::temp_dir().join(format!("p10-backup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let remote = Arc::new(S3Storage::from_store(
        Arc::new(object_store::memory::InMemory::new()),
        100,
    ));
    remote
        .put(
            &StorageKey::parse("old/实际%25.txt").unwrap(),
            Box::pin(stream::iter([Ok(Bytes::from_static(b"real bytes"))])),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    let router = StorageRouter::new(
        Arc::new(LocalStorage::new(root.join("local"), 100)),
        BTreeMap::from([("legacy".into(), remote)]),
        None,
        String::new(),
    )
    .unwrap();
    let catalog =
        vec![serde_json::json!({"path":"/api/s3file/old/实际%25.txt","storageState":"ready"})];
    let entries = stage_remote_objects(&router, &catalog, &root)
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].size, 10);
    assert_eq!(
        std::fs::read(root.join(&entries[0].path)).unwrap(),
        b"real bytes"
    );
    let missing =
        vec![serde_json::json!({"path":"/api/s3file/missing.txt","storageState":"ready"})];
    assert!(
        stage_remote_objects(&router, &missing, &root)
            .await
            .is_err()
    );
    std::fs::remove_dir_all(root).unwrap();
}
