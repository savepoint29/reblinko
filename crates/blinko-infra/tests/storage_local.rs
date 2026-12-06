use std::path::{Path, PathBuf};

use blinko_core::{
    AppError,
    ports::storage::{ObjectStorage, StorageKey, StoragePutOptions, StorageRange, StorageStream},
};
use blinko_infra::storage::LocalStorage;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use uuid::Uuid;

#[tokio::test]
async fn local_storage_contract_streams_put_get_metadata_exists_and_delete() {
    let root = temp_root("roundtrip");
    let storage = LocalStorage::new(&root, 1024 * 1024);
    let key = StorageKey::parse("folder1/挽救计划.epub").expect("key");
    let chunks = vec![
        Ok(Bytes::from_static(b"hello ")),
        Ok(Bytes::from("世界".as_bytes().to_vec())),
    ];
    let expected_size = chunks
        .iter()
        .map(|chunk| u64::try_from(chunk.as_ref().expect("chunk").len()).unwrap())
        .sum();

    storage.health().await.expect("storage health");
    let written = storage
        .put(
            &key,
            Box::pin(stream::iter(chunks)) as StorageStream,
            StoragePutOptions {
                expected_size: Some(expected_size),
            },
        )
        .await
        .expect("put");
    assert_eq!(written.key, key);
    assert_eq!(written.size, expected_size);
    assert!(storage.exists(&key).await.expect("exists"));

    let metadata = storage.metadata(&key).await.expect("metadata");
    assert_eq!(metadata.size, expected_size);

    let object = storage.get(&key).await.expect("get");
    assert_eq!(object.metadata.size, expected_size);
    let mut body = object.body;
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.expect("read chunk"));
    }
    assert_eq!(bytes, "hello 世界".as_bytes());

    assert!(storage.delete(&key).await.expect("delete"));
    assert!(!storage.exists(&key).await.expect("missing"));
    assert!(!storage.delete(&key).await.expect("idempotent delete"));

    cleanup(&root).await;
}

#[tokio::test]
async fn local_storage_supports_ranges_and_safe_moves() {
    let root = temp_root("range-move");
    let storage = LocalStorage::new(&root, 1024);
    let source = StorageKey::parse("legacy/folder/file.txt").expect("source");
    storage
        .put(
            &source,
            Box::pin(stream::iter(vec![Ok(Bytes::from_static(b"0123456789"))])),
            StoragePutOptions {
                expected_size: Some(10),
            },
        )
        .await
        .expect("put");

    let mut object = storage
        .get_range(
            &source,
            StorageRange {
                start: 2,
                end_inclusive: 5,
            },
        )
        .await
        .expect("range");
    let mut bytes = Vec::new();
    while let Some(chunk) = object.body.next().await {
        bytes.extend_from_slice(&chunk.expect("range chunk"));
    }
    assert_eq!(bytes, b"2345");

    let target = StorageKey::parse("legacy/renamed/file.txt").expect("target");
    storage.move_object(&source, &target).await.expect("move");
    assert!(!storage.exists(&source).await.expect("source gone"));
    assert!(storage.exists(&target).await.expect("target exists"));

    cleanup(&root).await;
}

#[tokio::test]
async fn local_storage_rejects_oversize_and_declared_size_mismatch_without_residue() {
    let root = temp_root("limits");
    let storage = LocalStorage::new(&root, 5);
    let key = StorageKey::parse("limits/file.bin").expect("key");

    let oversize = storage
        .put(
            &key,
            Box::pin(stream::iter(vec![
                Ok(Bytes::from_static(b"abc")),
                Ok(Bytes::from_static(b"def")),
            ])),
            StoragePutOptions::default(),
        )
        .await;
    assert!(matches!(oversize, Err(AppError::InvalidInput(_))));
    assert!(!storage.exists(&key).await.expect("no oversize object"));

    let mismatch = storage
        .put(
            &key,
            Box::pin(stream::iter(vec![Ok(Bytes::from_static(b"abc"))])),
            StoragePutOptions {
                expected_size: Some(4),
            },
        )
        .await;
    assert!(matches!(mismatch, Err(AppError::InvalidInput(_))));
    assert!(!storage.exists(&key).await.expect("no partial object"));

    cleanup(&root).await;
}

#[tokio::test]
async fn local_storage_source_error_does_not_publish_partial_file() {
    let root = temp_root("source-error");
    let storage = LocalStorage::new(&root, 1024);
    let key = StorageKey::parse("safe/object.txt").expect("key");
    let stream = stream::iter(vec![
        Ok(Bytes::from_static(b"partial")),
        Err(AppError::Internal("source failed".to_owned())),
    ]);

    let result = storage
        .put(&key, Box::pin(stream), StoragePutOptions::default())
        .await;
    assert!(matches!(result, Err(AppError::Internal(message)) if message == "source failed"));
    assert!(!storage.exists(&key).await.expect("partial not published"));

    let safe_dir = root.join("safe");
    let entries = read_names(&safe_dir).await;
    assert!(
        entries
            .iter()
            .all(|name| !name.starts_with(".blinko-upload-")),
        "temporary files must be removed: {entries:?}"
    );

    cleanup(&root).await;
}

#[tokio::test]
async fn local_storage_accepts_frozen_folder_marker_key() {
    let root = temp_root("folder-marker");
    let storage = LocalStorage::new(&root, 1024);
    let key = StorageKey::parse("folder1/.folder").expect("frozen folder marker");

    storage
        .put(
            &key,
            Box::pin(stream::iter(vec![Ok(Bytes::new())])),
            StoragePutOptions {
                expected_size: Some(0),
            },
        )
        .await
        .expect("write folder marker");
    assert!(storage.exists(&key).await.expect("folder marker exists"));

    cleanup(&root).await;
}

#[cfg(unix)]
#[tokio::test]
async fn local_storage_rejects_symlink_escape() {
    use std::os::unix::fs::symlink;

    let root = temp_root("symlink-root");
    let outside = temp_root("symlink-outside");
    tokio::fs::create_dir_all(&root).await.expect("root");
    tokio::fs::create_dir_all(&outside).await.expect("outside");
    symlink(&outside, root.join("escape")).expect("symlink");

    let storage = LocalStorage::new(&root, 1024);
    let key = StorageKey::parse("escape/file.txt").expect("key");
    let result = storage
        .put(
            &key,
            Box::pin(stream::iter(vec![Ok(Bytes::from_static(b"blocked"))])),
            StoragePutOptions::default(),
        )
        .await;
    assert!(matches!(result, Err(AppError::InvalidInput(_))));
    assert!(!outside.join("file.txt").exists());

    cleanup(&root).await;
    cleanup(&outside).await;
}

fn temp_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("blinko-rust-{label}-{}", Uuid::new_v4()))
}

async fn read_names(path: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(path).await else {
        return names;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names
}

async fn cleanup(path: &Path) {
    let _ = tokio::fs::remove_dir_all(path).await;
}
