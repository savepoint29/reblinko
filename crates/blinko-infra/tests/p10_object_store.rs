use blinko_core::{
    AppError,
    ports::storage::{ObjectStorage, StorageKey, StoragePutOptions, StorageRange},
};
use blinko_infra::storage::S3Storage;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use std::sync::Arc;
fn key(s: &str) -> StorageKey {
    StorageKey::parse(s).unwrap()
}
#[tokio::test]
async fn streaming_contract_preserves_keys_ranges_markers_and_collisions() {
    let storage =
        S3Storage::from_store(Arc::new(object_store::memory::InMemory::new()), 1024 * 1024);
    let reserved = key(".blinko-staging/not-an-upload");
    assert!(storage.ensure_empty_marker(&reserved).await.is_err());
    assert!(storage.get(&reserved).await.is_err());
    let k = key("历史/字%25#x.txt");
    storage
        .put(
            &k,
            Box::pin(stream::iter([Ok(Bytes::from_static(b"abcdef"))])),
            StoragePutOptions {
                expected_size: Some(6),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        storage
            .get_range(
                &k,
                StorageRange {
                    start: 1,
                    end_inclusive: 3
                }
            )
            .await
            .unwrap()
            .body
            .next()
            .await
            .unwrap()
            .unwrap(),
        b"bcd"[..]
    );
    let target = key("target/x.txt");
    storage.ensure_empty_marker(&target).await.unwrap();
    assert!(storage.move_object(&k, &target).await.is_err());
    assert!(storage.exists(&k).await.unwrap());
    storage.delete(&target).await.unwrap();
    storage.move_object(&k, &target).await.unwrap();
    assert!(!storage.exists(&k).await.unwrap());
    assert_eq!(storage.metadata(&target).await.unwrap().size, 6);
    assert!(storage.ensure_empty_marker(&target).await.is_err());
    assert!(storage.delete(&target).await.unwrap());
    assert!(!storage.delete(&target).await.unwrap());
}
#[tokio::test]
async fn failed_and_oversized_uploads_never_publish_partial_objects() {
    let storage = S3Storage::from_store(Arc::new(object_store::memory::InMemory::new()), 3);
    for (k, body, expected) in [
        ("oversize", vec![Ok(Bytes::from_static(b"abcd"))], None),
        ("short", vec![Ok(Bytes::from_static(b"a"))], Some(2)),
        (
            "broken",
            vec![
                Ok(Bytes::from_static(b"a")),
                Err(AppError::Internal("stream".into())),
            ],
            None,
        ),
    ] {
        let k = key(k);
        assert!(
            storage
                .put(
                    &k,
                    Box::pin(stream::iter(body)),
                    StoragePutOptions {
                        expected_size: expected
                    }
                )
                .await
                .is_err()
        );
        assert!(!storage.exists(&k).await.unwrap());
    }
}
