use blinko_infra::{
    config::AppConfig,
    postgres::Database,
    storage::{self, S3Profile},
};
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and local MinIO contract bucket"]
async fn durable_probe_and_bounded_read_only_inventory() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let p = S3Profile {
        id: format!("probe-{}", uuid::Uuid::new_v4().simple()),
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: "blinko-p10-contract".into(),
        region: "us-east-1".into(),
        access_key_id: "minioadmin".into(),
        secret_access_key: "minioadmin".into(),
        ..Default::default()
    };
    storage::save_profile(database.pool(), &p).await.unwrap();
    let result = storage::probe(database.pool(), &p).await.unwrap();
    assert_eq!(result["success"], true, "{result}");
    assert!(!result.to_string().contains("minioadmin"));
    let id = uuid::Uuid::parse_str(result["id"].as_str().unwrap()).unwrap();
    assert_eq!(
        storage::cleanup_probe(database.pool(), id).await.unwrap()["cleanup_state"],
        "complete"
    );
    let report = storage::management(database.pool(), Some(&p.id), 1)
        .await
        .unwrap();
    assert_eq!(report["read_only"], true);
    assert!(report["resources"].as_array().unwrap().len() <= 1);
    assert!(report["inventory"][0]["objects"].as_array().unwrap().len() <= 1);
    // Even a corrupt/manual probe row cannot authorize deleting foreign bytes.
    use blinko_core::ports::storage::{ObjectStorage, StorageKey, StoragePutOptions};
    let foreign_id = uuid::Uuid::new_v4();
    let foreign_key =
        StorageKey::parse(format!("blinko-diagnostics/{foreign_id}/probe.bin")).unwrap();
    let adapter = p.build(4096).unwrap();
    adapter
        .put(
            &foreign_key,
            Box::pin(futures_util::stream::iter([Ok(bytes::Bytes::from_static(
                b"foreign-fixture",
            ))])),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO storage_diagnostic_probes(id,profile,object_key) VALUES($1,$2,$3)")
        .bind(foreign_id)
        .bind(&p.id)
        .bind(foreign_key.as_str())
        .execute(database.pool())
        .await
        .unwrap();
    assert_eq!(
        storage::cleanup_probe(database.pool(), foreign_id)
            .await
            .unwrap()["cleanup_state"],
        "failed"
    );
    assert!(adapter.exists(&foreign_key).await.unwrap());
    adapter.delete(&foreign_key).await.unwrap();
    let missing = storage::cleanup_probe(database.pool(), uuid::Uuid::new_v4()).await;
    assert!(missing.is_err());
    sqlx::query("DELETE FROM storage_diagnostic_probes WHERE profile=$1")
        .bind(&p.id)
        .execute(database.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM storage_profiles WHERE id=$1")
        .bind(&p.id)
        .execute(database.pool())
        .await
        .unwrap();
}
