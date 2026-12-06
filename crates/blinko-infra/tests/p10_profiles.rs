use blinko_core::ports::storage::{ObjectStorage, StorageKey, StoragePutOptions};
use blinko_infra::storage::{LocalStorage, S3Profile, S3Storage, StorageRouter};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use std::{collections::BTreeMap, sync::Arc};
#[tokio::test]
async fn upload_default_does_not_change_local_or_legacy_identity() {
    let root = std::env::temp_dir().join(format!("p10-routing-{}", uuid::Uuid::new_v4()));
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "legacy".into(),
        Arc::new(S3Storage::from_store(
            Arc::new(object_store::memory::InMemory::new()),
            100,
        )),
    );
    profiles.insert(
        "next".into(),
        Arc::new(S3Storage::from_store(
            Arc::new(object_store::memory::InMemory::new()),
            100,
        )),
    );
    let storage = StorageRouter::new(
        Arc::new(LocalStorage::new(&root, 100)),
        profiles,
        Some("next".into()),
        "uploads-prefix".into(),
    )
    .unwrap();
    let raw = StorageKey::parse("x.txt").unwrap();
    assert_eq!(
        storage.upload_path(&raw).unwrap(),
        "/api/storage/next/uploads-prefix/x.txt"
    );
    for (path, bytes) in [
        ("/api/file/x.txt", b"local".as_slice()),
        ("/api/s3file/original-prefix/x.txt", b"old".as_slice()),
        ("/api/storage/next/uploads-prefix/x.txt", b"new".as_slice()),
    ] {
        let key = storage.key_for_path(path).unwrap();
        storage
            .put(
                &key,
                Box::pin(stream::iter([Ok(Bytes::copy_from_slice(bytes))])),
                StoragePutOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            storage
                .get(&key)
                .await
                .unwrap()
                .body
                .next()
                .await
                .unwrap()
                .unwrap(),
            bytes
        );
    }
    assert!(storage.key_for_path("/api/storage/missing/x").is_err());
    assert!(
        storage
            .key_for_path("/api/storage/next/.blinko-staging/x")
            .is_err()
    );
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn profile_validation_rejects_credential_urls_and_nonlocal_plaintext() {
    let profile = |endpoint: &str| S3Profile {
        id: "copy".into(),
        endpoint: endpoint.into(),
        bucket: "test".into(),
        region: "auto".into(),
        access_key_id: "id".into(),
        secret_access_key: "secret".into(),
        upload_prefix: String::new(),
        r2: true,
        ..Default::default()
    };
    for endpoint in [
        "https://id:secret@host",
        "http://example.com",
        "https://example.com/path",
        "https://example.com?secret=x",
    ] {
        assert!(profile(endpoint).validate().is_err());
    }
    assert!(profile("http://127.0.0.1:9000").validate().is_ok());
    let mut reserved = profile("http://127.0.0.1:9000");
    reserved.id = "local".into();
    assert!(reserved.validate().is_err());
    assert!(
        profile("https://account.r2.cloudflarestorage.com")
            .validate()
            .is_ok()
    );
}
#[test]
fn vendor_defaults_are_backward_compatible_and_secrets_are_write_only() {
    let old = serde_json::json!({"id":"old","endpoint":"https://example.com","bucket":"bucket","region":"auto","access_key_id":"PRIVATE_ID","secret_access_key":"PRIVATE_SECRET","r2":true});
    let profile: S3Profile = serde_json::from_value(old).unwrap();
    assert!(profile.public_cdn_origin.is_none());
    assert!(!profile.direct_upload_enabled);
    assert!(matches!(
        profile.addressing_style,
        blinko_infra::storage::AddressingStyle::Path
    ));
    let safe = profile.safe_view();
    assert!(!safe.to_string().contains("PRIVATE"));
    let templates = blinko_infra::storage::vendor_templates();
    assert_eq!(templates["templates"].as_array().unwrap().len(), 4);
    assert_eq!(templates["templates"][1]["region"], "auto");
    let mut altered = profile.clone();
    altered.addressing_style = blinko_infra::storage::AddressingStyle::Virtual;
    assert_eq!(profile.identity().unwrap(), altered.identity().unwrap());
    altered.public_cdn_origin = Some("https://secret:password@example.com".into());
    assert!(altered.validate().is_err());
}
