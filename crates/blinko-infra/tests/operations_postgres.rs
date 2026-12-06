use blinko_core::{
    ActorContext, application::operations::OperationsService, domain::operations::TransferNote,
};
use blinko_infra::{
    config::AppConfig,
    jobs::claim_next_job_for_kinds,
    maintenance::Maintenance,
    operations::{
        Repository,
        backup::{BackupConfig, restore},
    },
    postgres::Database,
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL 14 with pgvector and PG14/15 dump/restore clients"]
async fn async_operations_checkpoint_fence_permissions_and_clean_restore() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let database = Database::connect(&AppConfig::for_test(&url)).await.unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'superadmin') RETURNING id")
            .bind(format!("p8-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let other: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("p8-other-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let actor = ActorContext {
        account_id: owner.into(),
        role: "superadmin".into(),
    };
    let foreign = ActorContext {
        account_id: other.into(),
        role: "user".into(),
    };
    let root = std::env::temp_dir().join(format!("blinko-p8-{}", Uuid::new_v4()));
    let storage = root.join("files");
    std::fs::create_dir_all(storage.join("nested")).unwrap();
    std::fs::write(
        storage.join("nested/实际附件.txt"),
        "binary\0data\n真实内容",
    )
    .unwrap();
    std::fs::write(storage.join("historical.bin"), [0, 1, 128, 255]).unwrap();
    let folders = blinko_core::application::attachments::AttachmentService::new(
        Arc::new(blinko_infra::attachments::PostgresAttachmentRepository::new(pool.clone())),
        Arc::new(blinko_infra::storage::LocalStorage::new(
            &storage,
            1024 * 1024,
        )),
    );
    folders
        .create_folder(owner.into(), "空目录", None)
        .await
        .unwrap();
    folders
        .create_folder(owner.into(), "子目录", Some("空目录"))
        .await
        .unwrap();
    std::fs::remove_file(storage.join("空目录/子目录/.folder")).unwrap();
    let repaired = blinko_infra::attachments::repair::repair_folder_markers(
        pool,
        &blinko_infra::storage::LocalStorage::new(&storage, 1024 * 1024),
        false,
    )
    .await
    .unwrap();
    assert_eq!(repaired.missing, 1);
    let repo = Repository::new(pool.clone(), root.join("operations"));
    let service = OperationsService::new(Arc::new(repo.clone()));
    let backup = BackupConfig {
        database_url: url.clone(),
        storage_root: storage.clone(),
    };
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        repo.root.clone(),
        backup.clone(),
    )
    .unwrap();
    let registry = Arc::new(registry);
    let config = WorkerConfig {
        lease_duration: Duration::from_secs(10),
        heartbeat_interval: Duration::from_millis(50),
        ..WorkerConfig::default()
    };
    let note = TransferNote {
        content: "imported #P8/标签".into(),
        note_type: 1,
        is_archived: true,
        is_recycle: false,
        is_top: true,
        is_reviewed: true,
        metadata: Some(json!({"custom":"保留"})),
        sort_order: 7,
    };
    assert!(service.backup(&foreign).await.is_err());
    let import = service
        .import(&actor, &[note.clone(), note.clone()])
        .await
        .unwrap();
    assert!(service.find(&foreign, import.id).await.is_err());
    let mut conn = pool.acquire().await.unwrap();
    let mut job =
        claim_next_job_for_kinds(&mut conn, config.lease_duration, &["import.notes".into()])
            .await
            .unwrap()
            .unwrap();
    drop(conn);
    // Replaying the same current lease never creates duplicate notes/items.
    registry
        .get("import.notes")
        .unwrap()
        .handle(&job)
        .await
        .unwrap();
    registry
        .get("import.notes")
        .unwrap()
        .handle(&job)
        .await
        .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM data_operation_items WHERE operation_id=$1")
            .bind(import.id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(count, 2);
    let tags:i64=sqlx::query_scalar("SELECT count(*) FROM \"tagsToNote\" WHERE \"noteId\" IN (SELECT target_note_id FROM data_operation_items WHERE operation_id=$1)").bind(import.id).fetch_one(pool).await.unwrap();
    assert_eq!(tags, 4);
    blinko_infra::jobs::mark_job_succeeded(&mut pool.acquire().await.unwrap(), job.lease())
        .await
        .unwrap();
    // A stale lease cannot checkpoint or publish, even for an active operation.
    let stale = service
        .import(&actor, std::slice::from_ref(&note))
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    job = claim_next_job_for_kinds(&mut conn, config.lease_duration, &["import.notes".into()])
        .await
        .unwrap()
        .unwrap();
    drop(conn);
    sqlx::query("UPDATE jobs SET lease_generation=lease_generation+1 WHERE id=$1")
        .bind(job.id)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        registry
            .get("import.notes")
            .unwrap()
            .handle(&job)
            .await
            .is_err()
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM data_operation_items WHERE operation_id=$1")
            .bind(stale.id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    service.cancel(&actor, stale.id).await.unwrap();
    sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
        .bind(job.id)
        .execute(pool)
        .await
        .unwrap();
    let cancelled = service
        .import(&actor, std::slice::from_ref(&note))
        .await
        .unwrap();
    service.cancel(&actor, cancelled.id).await.unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, config).await.unwrap(),
        WorkerTick::Succeeded(_)
    ));
    assert_eq!(
        service.find(&actor, cancelled.id).await.unwrap().processed,
        0
    );
    // Inject a failure after the first committed item, then resume under a
    // new lease. A user-deleted committed note must not be resurrected.
    sqlx::query("CREATE FUNCTION p8_fail_import() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.content='P8 injected failure' THEN RAISE EXCEPTION 'fixture'; END IF; RETURN NEW; END $$").execute(pool).await.unwrap();
    sqlx::query("CREATE TRIGGER p8_fail_import BEFORE INSERT ON notes FOR EACH ROW EXECUTE FUNCTION p8_fail_import()").execute(pool).await.unwrap();
    let mut failure = note.clone();
    failure.content = "P8 injected failure".into();
    let resumed = service
        .import(&actor, &[note.clone(), failure])
        .await
        .unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, config).await.unwrap(),
        WorkerTick::Retried(_)
    ));
    assert_eq!(service.find(&actor, resumed.id).await.unwrap().processed, 1);
    let first: i32 = sqlx::query_scalar(
        "SELECT target_note_id FROM data_operation_items WHERE operation_id=$1 AND source_index=0",
    )
    .bind(resumed.id)
    .fetch_one(pool)
    .await
    .unwrap();
    blinko_core::ports::notes::NoteRepository::delete_owned(
        &blinko_infra::notes::PostgresNoteRepository::new(pool.clone()),
        actor.account_id,
        i64::from(first),
    )
    .await
    .unwrap();
    sqlx::query("DROP TRIGGER p8_fail_import ON notes")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DROP FUNCTION p8_fail_import()")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET available_at=now() WHERE id=(SELECT job_id FROM data_operations WHERE id=$1)").bind(resumed.id).execute(pool).await.unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, config).await.unwrap(),
        WorkerTick::Succeeded(_)
    ));
    assert_eq!(service.find(&actor, resumed.id).await.unwrap().processed, 2);
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes WHERE id=$1)")
        .bind(first)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!exists);
    let abandoned = service
        .import(&actor, std::slice::from_ref(&note))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE jobs SET state='dead' WHERE id=(SELECT job_id FROM data_operations WHERE id=$1)",
    )
    .bind(abandoned.id)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        service.find(&actor, abandoned.id).await.unwrap().state,
        "failed"
    );
    assert!(service.cancel(&actor, abandoned.id).await.is_err());
    let legacy_empty = blinko_core::domain::operations::TransferNote {
        content: String::new(),
        note_type: -1,
        metadata: Some(json!(["legacy", 1])),
        ..note.clone()
    };
    let legacy = service
        .import(&actor, std::slice::from_ref(&legacy_empty))
        .await
        .unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, config).await.unwrap(),
        WorkerTick::Succeeded(_)
    ));
    assert_eq!(service.find(&actor, legacy.id).await.unwrap().processed, 1);
    let export = service.export(&actor).await.unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, config).await.unwrap(),
        WorkerTick::Succeeded(_)
    ));
    let exported = service.find(&actor, export.id).await.unwrap();
    let (path, _) = repo.download(&exported).await.unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["notes"].as_array().unwrap().len(), 4);
    assert!(
        value["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["type"] == -1 && n["content"] == "" && n["metadata"].is_array())
    );
    assert_eq!(value["notes"][0]["metadata"]["custom"], "保留");
    assert!(value["notes"][0].get("id").is_none());
    assert!(value["notes"][0].get("isShare").is_none());
    std::fs::write(&path, b"tampered").unwrap();
    assert!(repo.download(&exported).await.is_err());
    let note_id:i32=sqlx::query_scalar("SELECT target_note_id FROM data_operation_items WHERE operation_id=$1 ORDER BY source_index LIMIT 1").bind(import.id).fetch_one(pool).await.unwrap();
    sqlx::query("INSERT INTO attachments(name,path,size,type,\"noteId\",\"accountId\",\"storageState\") VALUES('实际附件.txt','/api/file/nested/实际附件.txt',25,'text/plain',$1,$2,'ready')").bind(note_id).bind(owner).execute(pool).await.unwrap();
    // Exclusive lock must wait for an in-flight API/worker-style shared guard.
    let gate = Maintenance::new(pool);
    let reader = gate.shared().await.unwrap();
    let gate2 = gate.clone();
    let writer = tokio::spawn(async move { gate2.exclusive().await.unwrap() });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!writer.is_finished());
    drop(reader);
    let writer = writer.await.unwrap();
    assert!(gate.shared().await.is_err());
    drop(writer);
    assert!(gate.shared().await.is_ok());
    let backup_op = service.backup(&actor).await.unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, config).await.unwrap(),
        WorkerTick::Succeeded(_)
    ));
    let backup_op = service.find(&actor, backup_op.id).await.unwrap();
    let (archive, _) = repo.download(&backup_op).await.unwrap();
    assert!(
        service
            .find(
                &ActorContext {
                    account_id: owner.into(),
                    role: "user".into()
                },
                backup_op.id
            )
            .await
            .is_err()
    );
    let paused: bool = sqlx::query_scalar("SELECT owner_token IS NOT NULL FROM maintenance_state")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!paused);
    let restore_url = std::env::var("P8_RESTORE_DATABASE_URL").unwrap();
    let target = Database::connect(&AppConfig::for_test(&restore_url))
        .await
        .unwrap();
    let restore_root = root.join("restored-files");
    let restore_config = BackupConfig {
        database_url: restore_url,
        storage_root: restore_root.clone(),
    };
    // Corrupt archive validation leaves both target DB and storage untouched.
    let corrupt = root.join("corrupt.zip");
    let mut bytes = std::fs::read(&archive).unwrap();
    bytes[0] = 0;
    std::fs::write(&corrupt, bytes).unwrap();
    assert!(
        restore(target.pool(), &restore_config, &corrupt)
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname='public'")
        .fetch_one(target.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(!restore_root.exists());
    // A child-process failure after file publication must leave an empty,
    // reusable target directory (including when it is a volume mount).
    let mut unavailable = url::Url::parse(&restore_config.database_url).unwrap();
    unavailable.set_path("/p8_deliberately_missing_restore_database");
    let failing_config = BackupConfig {
        database_url: unavailable.to_string(),
        storage_root: restore_root.clone(),
    };
    assert!(
        restore(target.pool(), &failing_config, &archive)
            .await
            .is_err()
    );
    assert!(restore_root.is_dir());
    assert_eq!(std::fs::read_dir(&restore_root).unwrap().count(), 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname='public'")
        .fetch_one(target.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    let manifest = restore(target.pool(), &restore_config, &archive)
        .await
        .unwrap();
    assert_eq!(manifest.files.len(), 4);
    assert_eq!(
        std::fs::metadata(restore_root.join("空目录/.folder"))
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        std::fs::metadata(restore_root.join("空目录/子目录/.folder"))
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        std::fs::read(restore_root.join("nested/实际附件.txt")).unwrap(),
        std::fs::read(storage.join("nested/实际附件.txt")).unwrap()
    );
    assert_eq!(
        std::fs::read(restore_root.join("historical.bin")).unwrap(),
        vec![0, 1, 128, 255]
    );
    target.migrate().await.unwrap();
    assert!(
        restore(target.pool(), &restore_config, &archive)
            .await
            .is_err()
    );
    let ready: i64 =
        sqlx::query_scalar("SELECT count(*) FROM attachments WHERE \"storageState\"='ready'")
            .fetch_one(target.pool())
            .await
            .unwrap();
    assert_eq!(ready, 3);
    let reset: bool = sqlx::query_scalar("SELECT owner_token IS NULL FROM maintenance_state")
        .fetch_one(target.pool())
        .await
        .unwrap();
    assert!(reset);
    // Marker repair must never make a missing ordinary attachment acceptable.
    sqlx::query(r#"INSERT INTO attachments(name,path,size,type,"accountId","storageState") VALUES('missing.bin','/api/file/missing.bin',12,'application/octet-stream',$1,'ready')"#)
        .bind(owner).execute(pool).await.unwrap();
    let report = blinko_infra::attachments::repair::repair_folder_markers(
        pool,
        &blinko_infra::storage::LocalStorage::new(&storage, 1024 * 1024),
        false,
    )
    .await
    .unwrap();
    assert_eq!(report.missing, 0);
    assert!(!storage.join("missing.bin").exists());
    let rejected = service.backup(&actor).await.unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, config).await.unwrap(),
        WorkerTick::Retried(_)
    ));
    assert!(
        service
            .find(&actor, rejected.id)
            .await
            .unwrap()
            .artifact
            .is_none()
    );
    std::fs::remove_dir_all(root).unwrap();
}
