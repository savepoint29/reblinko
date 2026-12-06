use blinko_core::{
    AppError,
    ports::storage::{ObjectStorage, StorageKey, StoragePutOptions, StorageRange},
};
use blinko_infra::storage::S3Profile;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
#[tokio::test]
#[ignore = "requires local isolated MinIO contract bucket; never a production bucket"]
async fn actual_s3_signing_key_encoding_multipart_range_and_no_overwrite() {
    let profile = S3Profile {
        id: "contract".into(),
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: "blinko-p10-contract".into(),
        region: "us-east-1".into(),
        access_key_id: "minioadmin".into(),
        secret_access_key: "minioadmin".into(),
        upload_prefix: String::new(),
        r2: false,
        ..Default::default()
    };
    let storage = profile.build(16 * 1024 * 1024).unwrap();
    let prefix = format!("contract-{}/", uuid::Uuid::new_v4());
    let key = StorageKey::parse(format!("{prefix}历史/百分%25#空 格.bin")).unwrap();
    let payload = Bytes::from(vec![0x53; 11 * 1024 * 1024]);
    storage
        .put(
            &key,
            Box::pin(stream::iter([Ok(payload.clone())])),
            StoragePutOptions {
                expected_size: Some(payload.len() as u64),
            },
        )
        .await
        .unwrap();
    let mut object = storage
        .get_range(
            &key,
            StorageRange {
                start: 5 * 1024 * 1024 - 1,
                end_inclusive: 5 * 1024 * 1024 + 1,
            },
        )
        .await
        .unwrap();
    let mut range = Vec::new();
    while let Some(chunk) = object.body.next().await {
        range.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(range, vec![0x53; 3]);
    assert!(
        storage
            .put(
                &key,
                Box::pin(stream::iter([Ok(Bytes::from_static(b"overwrite"))])),
                StoragePutOptions::default()
            )
            .await
            .is_err()
    );
    assert_eq!(
        storage.metadata(&key).await.unwrap().size,
        payload.len() as u64
    );
    let target = StorageKey::parse(format!("{prefix}renamed.bin")).unwrap();
    storage.move_object(&key, &target).await.unwrap();
    assert!(!storage.exists(&key).await.unwrap());
    assert_eq!(
        storage.metadata(&target).await.unwrap().size,
        payload.len() as u64
    );
    let failed = StorageKey::parse(format!("{prefix}failed.bin")).unwrap();
    assert!(
        storage
            .put(
                &failed,
                Box::pin(stream::iter([
                    Ok(payload),
                    Err(AppError::Internal("interrupted".into()))
                ])),
                StoragePutOptions::default()
            )
            .await
            .is_err()
    );
    assert!(!storage.exists(&failed).await.unwrap());
    storage.delete(&target).await.unwrap();
}
