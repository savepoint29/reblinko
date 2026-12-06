//! Explicit isolated MinIO/PostgreSQL acceptance; all keys are test-owned.
use blinko_core::{
    ActorContext,
    application::{attachments::AttachmentService, operations::OperationsService},
    domain::attachment::AttachmentUpload,
    ports::storage::{ObjectStorage, StoragePutOptions},
};
use blinko_infra::{
    attachments::PostgresAttachmentRepository,
    config::AppConfig,
    operations::{
        Repository,
        backup::{BackupConfig, restore},
    },
    postgres::Database,
    storage::{S3Profile, read_storage, save_profile, set_default},
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick},
};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and local MinIO source/empty restore buckets"]
async fn remote_resources_move_restart_backup_and_independent_restore() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let database = Database::connect(&AppConfig::for_test(&url)).await.unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let owner: i32 = sqlx::query_scalar(
        "INSERT INTO accounts(name,role) VALUES('s3-owner','superadmin') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let root = std::env::temp_dir().join(format!("p10-full-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("files")).unwrap();
    let profile = S3Profile {
        id: "legacy".into(),
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: "blinko-p10-contract".into(),
        region: "us-east-1".into(),
        access_key_id: "minioadmin".into(),
        secret_access_key: "minioadmin".into(),
        upload_prefix: format!("owned-{}", uuid::Uuid::new_v4()),
        r2: false,
        ..Default::default()
    };
    save_profile(pool, &profile).await.unwrap();
    set_default(pool, Some("legacy")).await.unwrap();
    let storage = read_storage(pool, root.join("files").to_str().unwrap(), 104857600)
        .await
        .unwrap();
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(pool.clone())),
        storage.clone(),
    );
    let bytes = Bytes::from_static(b"real remote bytes");
    let a = service
        .upload(
            owner.into(),
            &AttachmentUpload {
                name: "历史%25.txt".into(),
                attachment_type: "text/plain".into(),
                note_id: None,
                expected_size: Some(bytes.len() as u64),
                metadata: None,
            },
            Box::pin(stream::iter([Ok(bytes.clone())])),
        )
        .await
        .unwrap();
    assert!(a.path.starts_with("/api/storage/legacy/"));
    assert!(service.content(owner as i64 + 1, a.id).await.is_err());
    let source = storage.key_for_path(&a.path).unwrap();
    let location = blinko_core::ports::storage::StorageLocation::parse(&a.path).unwrap();
    let parent = location.key().as_str().rsplit_once('/').unwrap().0;
    let target_path = location
        .with_key(&format!("{parent}/recovered.txt"))
        .unwrap();
    let target = storage.key_for_path(&target_path).unwrap();
    // Simulate process death after conditional copy, before source deletion.
    storage
        .put(
            &target,
            Box::pin(stream::iter([Ok(bytes.clone())])),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO file_operations(id,attachment_id,account_id,source_path,target_path,target_name,target_prefix,target_depth,sha256,size) VALUES($1,$2,$3,$4,$5,'recovered.txt',$6,$7,$8,$9)").bind(uuid::Uuid::new_v4()).bind(a.id as i32).bind(owner).bind(&a.path).bind(&target_path).bind(&a.prefix_path).bind(a.depth).bind(hex::encode(Sha256::digest(&bytes))).bind(bytes.len() as i64).execute(pool).await.unwrap();
    assert_eq!(
        blinko_infra::attachments::relocation::recover(pool, storage.as_ref(), true)
            .await
            .unwrap(),
        1
    );
    assert!(storage.exists(&source).await.unwrap());
    // Reconstruct storage from persisted config, like a restarted worker/server.
    let restarted = read_storage(pool, root.join("files").to_str().unwrap(), 104857600)
        .await
        .unwrap();
    blinko_infra::attachments::relocation::recover(pool, restarted.as_ref(), false)
        .await
        .unwrap();
    assert!(!restarted.exists(&source).await.unwrap());
    assert_eq!(
        service
            .content(owner.into(), a.id)
            .await
            .unwrap()
            .1
            .body
            .next()
            .await
            .unwrap()
            .unwrap(),
        bytes
    );
    let repo = Repository::new(pool.clone(), root.join("operations"));
    let ops = OperationsService::new(Arc::new(repo.clone()));
    let actor = ActorContext {
        account_id: owner.into(),
        role: "superadmin".into(),
    };
    let config = BackupConfig {
        database_url: url,
        storage_root: root.join("files"),
    };
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        repo.root.clone(),
        config.clone(),
    )
    .unwrap();
    let registry = Arc::new(registry);
    // A pending capability belongs to the source deployment and must never be
    // replayed by a restored copy, even though its profile snapshot is in the dump.
    let mut direct_profile = profile.clone();
    direct_profile.direct_upload_enabled = true;
    save_profile(pool, &direct_profile).await.unwrap();
    let pending = blinko_infra::attachments::direct_upload::initiate(
        pool,
        owner.into(),
        blinko_infra::attachments::direct_upload::Initiate {
            name: "pending-copy.txt".into(),
            size: 4,
            content_type: "text/plain".into(),
            note_id: None,
            profile_id: "legacy".into(),
        },
        100,
    )
    .await
    .unwrap();
    let op = ops.backup(&actor).await.unwrap();
    assert!(matches!(
        worker_tick(
            pool,
            &registry,
            WorkerConfig {
                lease_duration: Duration::from_secs(30),
                ..Default::default()
            }
        )
        .await
        .unwrap(),
        WorkerTick::Succeeded(_)
    ));
    let op = ops.find(&actor, op.id).await.unwrap();
    let (archive, _) = repo.download(&op).await.unwrap();
    let target_db = Database::connect(&AppConfig::for_test(
        std::env::var("P8_RESTORE_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    let restore_config = BackupConfig {
        database_url: std::env::var("P8_RESTORE_DATABASE_URL").unwrap(),
        storage_root: root.join("restored"),
    };
    let manifest = restore(target_db.pool(), &restore_config, &archive)
        .await
        .unwrap();
    assert_eq!(manifest.format, "blinko-backup-v2");
    assert_eq!(manifest.objects.len(), 1);
    let fenced:bool=sqlx::query_scalar("SELECT cleanup_done AND state='expired' AND NOT(profile_snapshot ? 'secret_access_key') FROM direct_upload_sessions WHERE id=$1").bind(pending.session_id).fetch_one(target_db.pool()).await.unwrap();
    assert!(fenced);
    let pending_state: String =
        sqlx::query_scalar("SELECT \"storageState\" FROM attachments WHERE id=$1")
            .bind(pending.attachment_id)
            .fetch_one(target_db.pool())
            .await
            .unwrap();
    assert_eq!(pending_state, "failed");
    let replayable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind=$1 AND state IN ('pending','running')",
    )
    .bind(blinko_infra::attachments::direct_upload::CLEANUP_JOB)
    .fetch_one(target_db.pool())
    .await
    .unwrap();
    assert_eq!(replayable, 0);
    let source_untouched:bool=sqlx::query_scalar("SELECT NOT cleanup_done AND state='pending' AND profile_snapshot ? 'secret_access_key' FROM direct_upload_sessions WHERE id=$1").bind(pending.session_id).fetch_one(pool).await.unwrap();
    assert!(source_untouched);

    let restored = read_storage(
        target_db.pool(),
        restore_config.storage_root.to_str().unwrap(),
        104857600,
    )
    .await
    .unwrap();
    let restored_key = restored.key_for_path(&target_path).unwrap();
    assert_eq!(
        restored
            .get(&restored_key)
            .await
            .unwrap()
            .body
            .next()
            .await
            .unwrap()
            .unwrap(),
        bytes
    );
    assert!(
        restarted.exists(&target).await.unwrap(),
        "source bucket must remain unchanged by restore"
    );
    restored.delete(&restored_key).await.unwrap();
    restarted.delete(&target).await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
