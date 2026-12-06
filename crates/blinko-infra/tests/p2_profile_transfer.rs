use blinko_core::ports::storage::{ObjectStorage, StorageKey, StoragePutOptions};
use blinko_infra::storage::{LocalStorage, S3Storage, StorageRouter};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use std::{collections::BTreeMap, sync::Arc};
async fn put(s: &dyn ObjectStorage, key: &StorageKey, bytes: &'static [u8]) {
    s.put(
        key,
        Box::pin(stream::iter([Ok(Bytes::from_static(bytes))])),
        StoragePutOptions::default(),
    )
    .await
    .unwrap();
}
async fn read(s: &dyn ObjectStorage, key: &StorageKey) -> Vec<u8> {
    let mut object = s.get(key).await.unwrap();
    let mut out = vec![];
    while let Some(chunk) = object.body.next().await {
        out.extend_from_slice(&chunk.unwrap());
    }
    out
}
#[tokio::test]
async fn cross_profile_moves_preserve_actual_bytes_and_never_overwrite() {
    let root = std::env::temp_dir().join(format!("p2-transfer-{}", uuid::Uuid::new_v4()));
    let profiles = ["bucket-a", "bucket-b"]
        .into_iter()
        .map(|id| {
            (
                id.to_owned(),
                Arc::new(S3Storage::from_store(
                    Arc::new(object_store::memory::InMemory::new()),
                    4096,
                )),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let router = StorageRouter::new(
        Arc::new(LocalStorage::new(&root, 4096)),
        profiles,
        Some("bucket-b".into()),
        "default-must-not-affect-source".into(),
    )
    .unwrap();
    for (source, target) in [
        (
            "/api/file/源 100%25.bin",
            "/api/storage/bucket-a/copied.bin",
        ),
        (
            "/api/storage/bucket-a/copied.bin",
            "/api/storage/bucket-b/other-prefix/copied.bin",
        ),
        (
            "/api/storage/bucket-b/other-prefix/copied.bin",
            "/api/file/restored.bin",
        ),
    ] {
        let source = router.key_for_path(source).unwrap();
        let target = router.key_for_path(target).unwrap();
        if !router.exists(&source).await.unwrap() {
            put(&router, &source, b"full payload\0\xff unicode path").await;
        }
        router.move_object(&source, &target).await.unwrap();
        assert!(!router.exists(&source).await.unwrap());
        assert_eq!(
            read(&router, &target).await,
            b"full payload\0\xff unicode path"
        );
    }
    let source = StorageKey::parse("local/retained.bin").unwrap();
    let target = StorageKey::parse("s3/bucket-b/foreign.bin").unwrap();
    put(&router, &source, b"source").await;
    put(&router, &target, b"unrelated").await;
    assert!(router.move_object(&source, &target).await.is_err());
    assert_eq!(read(&router, &source).await, b"source");
    assert_eq!(read(&router, &target).await, b"unrelated");
    std::fs::remove_dir_all(root).unwrap();
}
