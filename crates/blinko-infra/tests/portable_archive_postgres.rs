use blinko_core::{
    ActorContext, application::operations::OperationsService, domain::operations::ExportSelection,
};
use blinko_infra::{
    config::AppConfig,
    operations::{Repository, backup::BackupConfig},
    postgres::Database,
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick},
};
use std::sync::Arc;
use uuid::Uuid;
type RoundtripRow = (
    i32,
    String,
    String,
    String,
    bool,
    bool,
    bool,
    bool,
    serde_json::Value,
    i32,
);

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn markdown_and_zip_export_preserve_note_fields_and_time() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("archive-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let note:i32=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\",\"isTop\",\"createdAt\",\"updatedAt\") VALUES('Hello #portable',1,$1,true,'2020-01-02T03:04:05.123456Z','2021-02-03T04:05:06.789123Z') RETURNING id").bind(owner).fetch_one(pool).await.unwrap();
    let actor = ActorContext {
        account_id: owner.into(),
        role: "user".into(),
    };
    let root = std::env::temp_dir().join(format!("archive-{}", Uuid::new_v4()));
    let repo = Repository::new(pool.clone(), &root);
    let service = OperationsService::new(Arc::new(repo.clone()));
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: root.join("files"),
        },
    )
    .unwrap();
    let registry = Arc::new(registry);
    for format in ["markdown", "zip"] {
        let op = service
            .export_selection(
                &actor,
                &ExportSelection {
                    format: format.into(),
                    note_ids: Some(vec![note.into()]),
                },
            )
            .await
            .expect("Markdown and ZIP are supported native transfer formats");
        assert!(matches!(
            worker_tick(pool, &registry, WorkerConfig::default())
                .await
                .unwrap(),
            WorkerTick::Succeeded(_)
        ));
        let op = service.find(&actor, op.id).await.unwrap();
        assert_eq!(op.state, "succeeded");
        let (path, mime) = repo.download(&op).await.unwrap();
        let bytes = std::fs::read(path).unwrap();
        if format == "markdown" {
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.starts_with("---\n"));
            assert!(text.contains("2020-01-02T03:04:05.123456Z"));
            assert!(text.ends_with("Hello #portable"));
            assert_eq!(mime, "text/markdown; charset=utf-8");
        } else {
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
            let manifest: serde_json::Value =
                serde_json::from_reader(zip.by_name("manifest.json").unwrap()).unwrap();
            assert_eq!(manifest["format"], "blinko-markdown-v1");
            assert_eq!(manifest["notes"][0]["note"]["note"]["is_top"], true);
            assert_eq!(mime, "application/zip");
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

async fn claim(
    pool: &sqlx::PgPool,
    registry: &JobHandlerRegistry,
    kind: &str,
    lease: std::time::Duration,
) -> blinko_infra::jobs::ClaimedJob {
    let job = blinko_infra::jobs::claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        lease,
        &[kind.into()],
    )
    .await
    .unwrap()
    .unwrap();
    let result = registry.get(kind).unwrap().handle(&job).await;
    result.unwrap();
    blinko_infra::jobs::mark_job_succeeded(&mut pool.acquire().await.unwrap(), job.lease())
        .await
        .unwrap();
    job
}
async fn exported(
    pool: &sqlx::PgPool,
    repo: &Repository,
    registry: &JobHandlerRegistry,
    owner: i32,
    ids: Vec<i64>,
) -> Vec<u8> {
    use blinko_core::ports::operations::OperationsRepository;
    let op = repo
        .transfer_export(
            owner.into(),
            &blinko_contract::operations::TransferExportRequest {
                format: "zip".into(),
                note_ids: Some(ids),
            },
        )
        .await
        .unwrap();
    claim(
        pool,
        registry,
        "export.notes",
        std::time::Duration::from_secs(30),
    )
    .await;
    let op = repo.find(owner.into(), op.id).await.unwrap().unwrap();
    let (path, _) = repo.download(&op).await.unwrap();
    std::fs::read(path).unwrap()
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and loopback MinIO"]
async fn zip_actual_attachment_roundtrip_local_and_minio_retries_cancel_and_owner_isolation() {
    use blinko_core::{
        domain::operations::Operation,
        ports::{operations::OperationsRepository, storage::ObjectStorage},
    };
    use blinko_infra::storage::{LiveStorage, S3Profile, save_profile, set_default};
    use sha2::{Digest, Sha256};
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let root = std::env::temp_dir().join(format!("archive-bytes-{}", Uuid::new_v4()));
    let files = root.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let repo = Repository::new(pool.clone(), root.join("operations"));
    let source: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("source-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let object = format!("owned-{}/图片%25# file.bin", Uuid::new_v4());
    std::fs::create_dir_all(files.join(&object).parent().unwrap()).unwrap();
    let bytes = b"actual portable bytes\0\x01\x02";
    std::fs::write(files.join(&object), bytes).unwrap();
    let catalog = format!("/api/file/{object}");
    let content = format!(
        "# portable\n![attachment]({})\n[external](https://example.test/picture.png)",
        blinko_infra::operations::archive::uri(&catalog)
    );
    let mut source_ids = vec![];
    for _ in 0..2 {
        let id:i32=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\",\"isArchived\",\"isRecycle\",\"isTop\",\"isReviewed\",metadata,\"sortOrder\",\"createdAt\",\"updatedAt\") VALUES($1,1,$2,true,true,true,true,'{\"fixture\":true}',7,'2020-01-02T03:04:05.123456Z','2021-02-03T04:05:06.789123Z') RETURNING id").bind(&content).bind(source).fetch_one(pool).await.unwrap();
        source_ids.push(id as i64);
    }
    let source_attachment:i32=sqlx::query_scalar("INSERT INTO attachments(name,path,size,type,\"accountId\",\"noteId\") VALUES('图片%25# file.bin',$1,$2::text::numeric,'application/octet-stream',$3,$4) RETURNING id").bind(&catalog).bind(bytes.len().to_string()).bind(source).bind(source_ids[0] as i32).fetch_one(pool).await.unwrap();
    // One source uses the current stable ID while the second remains historical.
    sqlx::query("UPDATE notes SET content=$1 WHERE id=$2")
        .bind(format!("# portable\n![attachment](/api/v2/resources/{source_attachment}/content)\n[external](https://example.test/picture.png)"))
        .bind(source_ids[0] as i32).execute(pool).await.unwrap();

    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        repo.root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: files.clone(),
        },
    )
    .unwrap();
    let archive = exported(pool, &repo, &registry, source, source_ids.clone()).await;
    let parsed = blinko_infra::operations::archive::parse(pool, &archive, 100 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(parsed.batch.notes.len(), 2);
    assert_eq!(parsed.manifest.assets.len(), 1);
    assert_eq!(
        parsed.manifest.assets[0].sha256,
        hex::encode(Sha256::digest(bytes))
    );
    assert_eq!(
        repo.preflight_format(source.into(), "zip", &archive)
            .await
            .unwrap()
            .duplicate_count,
        2
    );
    // Import into a fresh Local root: source objects are not available there.
    let destination_files = root.join("destination-files");
    std::fs::create_dir_all(&destination_files).unwrap();
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        repo.root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: destination_files.clone(),
        },
    )
    .unwrap();
    let live = LiveStorage::new(
        pool.clone(),
        destination_files.to_string_lossy().into_owned(),
        100 * 1024 * 1024,
    )
    .await
    .unwrap();
    blinko_infra::attachment_jobs::register_attachment_job_handlers(
        &mut registry,
        pool.clone(),
        live.clone(),
    )
    .unwrap();
    let mut objects_to_delete = Vec::new();
    for remote in [false, true] {
        let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
            .bind(format!("destination-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
        if remote {
            let profile = S3Profile {
                id: "archive-minio".into(),
                endpoint: "http://127.0.0.1:9000".into(),
                bucket: "blinko-p10-contract".into(),
                region: "us-east-1".into(),
                access_key_id: "minioadmin".into(),
                secret_access_key: "minioadmin".into(),
                upload_prefix: format!("archive-owned-{}", Uuid::new_v4()),
                r2: false,
                ..Default::default()
            };
            save_profile(pool, &profile).await.unwrap();
            set_default(pool, Some("archive-minio")).await.unwrap();
        } else {
            set_default(pool, None).await.unwrap();
        }
        let preview = repo
            .preflight_format(owner.into(), "zip", &archive)
            .await
            .unwrap();
        assert_eq!(preview.new_count, 2);
        assert!(
            repo.submit_preview(source.into(), Uuid::parse_str(&preview.preview_id).unwrap())
                .await
                .is_err()
        );
        let op = repo
            .submit_preview(owner.into(), Uuid::parse_str(&preview.preview_id).unwrap())
            .await
            .unwrap();
        assert!(repo.find(source.into(), op.id).await.unwrap().is_none());
        claim(
            pool,
            &registry,
            "import.notes",
            std::time::Duration::from_secs(30),
        )
        .await;
        let result: Operation = repo.find(owner.into(), op.id).await.unwrap().unwrap();
        assert_eq!(result.state, "succeeded");
        assert_eq!(result.artifact.unwrap()["new_count"], 2);
        let notes:Vec<RoundtripRow>=sqlx::query_as("SELECT id,content,to_char(\"createdAt\" AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),to_char(\"updatedAt\" AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),\"isArchived\",\"isRecycle\",\"isTop\",\"isReviewed\",metadata::jsonb,\"sortOrder\" FROM notes WHERE \"accountId\"=$1 ORDER BY id").bind(owner).fetch_all(pool).await.unwrap();
        assert_eq!(notes.len(), 2);
        assert_ne!(notes[0].0, notes[1].0);
        // Equal original text is two distinct sources; each target receives its own
        // unique attachment catalog path, so rewritten target bodies differ.
        for (id, body, created, updated, archived, recycle, top, reviewed, metadata, sort) in &notes
        {
            assert!(!source_ids.contains(&i64::from(*id)));
            assert_eq!(created, "2020-01-02T03:04:05.123456Z");
            assert_eq!(updated, "2021-02-03T04:05:06.789123Z");
            assert!(*archived && *recycle && *top && *reviewed);
            assert_eq!(*sort, 7);
            assert_eq!(metadata, &serde_json::json!({"fixture":true}));
            assert!(!body.contains(&blinko_infra::operations::archive::uri(&catalog)));
            let target:String=sqlx::query_scalar("SELECT path FROM attachments WHERE \"accountId\"=$1 AND \"noteId\"=$2 AND \"storageState\"='ready'").bind(owner).bind(id).fetch_one(pool).await.unwrap();
            let target_id: i32 = sqlx::query_scalar("SELECT id FROM attachments WHERE path=$1")
                .bind(&target)
                .fetch_one(pool)
                .await
                .unwrap();
            assert_ne!(target_id, source_attachment);
            assert!(body.contains(&format!("/api/v2/resources/{target_id}/content")));
            assert_eq!(target.starts_with("/api/storage/archive-minio/"), remote);
            let snapshot = live.snapshot().await.unwrap().unwrap();
            let key = snapshot.key_for_path(&target).unwrap();
            let mut data = Vec::new();
            use futures_util::StreamExt;
            let mut object = snapshot.get(&key).await.unwrap();
            while let Some(chunk) = object.body.next().await {
                data.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(data, bytes);
            objects_to_delete.push(target);
        }
        let again = repo
            .preflight_format(owner.into(), "zip", &archive)
            .await
            .unwrap();
        assert_eq!(again.duplicate_count, 2);
        let repeat = repo
            .submit_preview(owner.into(), Uuid::parse_str(&again.preview_id).unwrap())
            .await
            .unwrap();
        claim(
            pool,
            &registry,
            "import.notes",
            std::time::Duration::from_secs(30),
        )
        .await;
        assert_eq!(
            repo.find(owner.into(), repeat.id)
                .await
                .unwrap()
                .unwrap()
                .artifact
                .unwrap()["duplicate_count"],
            2
        );
        let reexport = exported(
            pool,
            &repo,
            &registry,
            owner,
            notes.iter().map(|n| n.0 as i64).collect(),
        )
        .await;
        assert_eq!(
            repo.preflight_format(owner.into(), "zip", &reexport)
                .await
                .unwrap()
                .duplicate_count,
            2
        );
        sqlx::query("UPDATE notes SET content='user edit' WHERE id=$1")
            .bind(notes[0].0)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM notes WHERE id=$1")
            .bind(notes[1].0)
            .execute(pool)
            .await
            .unwrap();
        let unchanged = repo
            .preflight_format(owner.into(), "zip", &archive)
            .await
            .unwrap();
        assert_eq!(unchanged.duplicate_count, 2);
        // A changed package is a conflict, never an overwrite or resurrection.
        let mut changed = parsed.manifest.clone();
        changed.notes[0].note.note.content.push_str(" changed");
        let mut changed_files = parsed.files.clone();
        let body = blinko_infra::operations::markdown::rewrite(
            &changed.notes[0].note.note.content,
            &changed.notes[0]
                .links
                .iter()
                .map(|(d, p)| {
                    (
                        d.clone(),
                        format!("../{}", blinko_infra::operations::archive::uri(p)),
                    )
                })
                .collect(),
        )
        .unwrap();
        let value = serde_json::json!({"source_namespace":changed.notes[0].note.source_namespace,"source_id":changed.notes[0].note.source_id,"created_at":changed.notes[0].note.created_at,"updated_at":changed.notes[0].note.updated_at,"type":1,"is_archived":true,"is_recycle":true,"is_top":true,"is_reviewed":true,"metadata":{"fixture":true},"sort_order":7});
        changed_files.insert(
            changed.notes[0].path.clone(),
            blinko_infra::operations::markdown::render(&value, &body).unwrap(),
        );
        changed_files.remove("manifest.json");
        let changed_bytes =
            blinko_infra::operations::archive::pack(&changed, &changed_files).unwrap();
        assert_eq!(
            repo.preflight_format(owner.into(), "zip", &changed_bytes)
                .await
                .unwrap()
                .conflict_count,
            1
        );
        // Lease expiration after upload rolls back note publication but retains a
        // durable intent/object. A retry reuses that exact object and catalog ID.
        let retry_owner: i32 =
            sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
                .bind(format!("retry-{}", Uuid::new_v4()))
                .fetch_one(pool)
                .await
                .unwrap();
        let p = repo
            .preflight_format(retry_owner.into(), "zip", &archive)
            .await
            .unwrap();
        let retry = repo
            .submit_preview(retry_owner.into(), Uuid::parse_str(&p.preview_id).unwrap())
            .await
            .unwrap();
        sqlx::query("CREATE FUNCTION archive_delay_item() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(0.3); RETURN NEW; END $$").execute(pool).await.unwrap();
        sqlx::query("CREATE TRIGGER archive_delay_item BEFORE INSERT ON data_operation_items FOR EACH ROW EXECUTE FUNCTION archive_delay_item()").execute(pool).await.unwrap();
        let job = blinko_infra::jobs::claim_next_job_for_kinds(
            &mut pool.acquire().await.unwrap(),
            std::time::Duration::from_millis(250),
            &["import.notes".into()],
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            registry
                .get("import.notes")
                .unwrap()
                .handle(&job)
                .await
                .is_err()
        );
        sqlx::query("DROP TRIGGER archive_delay_item ON data_operation_items")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DROP FUNCTION archive_delay_item()")
            .execute(pool)
            .await
            .unwrap();
        let pending:Vec<(i32,String)>=sqlx::query_as("SELECT id,path FROM attachments WHERE \"accountId\"=$1 AND \"storageState\"='pending' ORDER BY id").bind(retry_owner).fetch_all(pool).await.unwrap();
        assert_eq!(pending.len(), 2);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
            .bind(retry_owner)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        if remote {
            repo.cancel(retry_owner.into(), retry.id).await.unwrap();
            sqlx::query("UPDATE jobs SET state='succeeded' WHERE id=$1")
                .bind(job.id)
                .execute(pool)
                .await
                .unwrap();
            for _ in 0..2 {
                claim(
                    pool,
                    &registry,
                    "attachment.object_cleanup",
                    std::time::Duration::from_secs(30),
                )
                .await;
            }
            let remaining: i64 =
                sqlx::query_scalar("SELECT count(*) FROM attachments WHERE \"accountId\"=$1")
                    .bind(retry_owner)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(remaining, 0);
            let snapshot = live.snapshot().await.unwrap().unwrap();
            for (_, path) in pending {
                assert!(
                    !snapshot
                        .exists(&snapshot.key_for_path(&path).unwrap())
                        .await
                        .unwrap()
                );
            }
        } else {
            claim(
                pool,
                &registry,
                "import.notes",
                std::time::Duration::from_secs(30),
            )
            .await;
            let ready:Vec<(i32,String)>=sqlx::query_as("SELECT id,path FROM attachments WHERE \"accountId\"=$1 AND \"storageState\"='ready' ORDER BY id").bind(retry_owner).fetch_all(pool).await.unwrap();
            assert_eq!(ready, pending);
            objects_to_delete.extend(ready.into_iter().map(|(_, p)| p));
        }
    }
    let snapshot = live.snapshot().await.unwrap().unwrap();
    for path in objects_to_delete {
        snapshot
            .delete(&snapshot.key_for_path(&path).unwrap())
            .await
            .unwrap();
    }
    set_default(pool, None).await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn zip_concurrent_note_and_resource_changes_do_not_publish() {
    use blinko_core::ports::operations::OperationsRepository;
    let mut config = AppConfig::for_test(std::env::var("TEST_DATABASE_URL").unwrap());
    config.database_max_connections = 6;
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let root = std::env::temp_dir().join(format!("archive-snapshot-{}", Uuid::new_v4()));
    let files = root.join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("object"), b"bytes").unwrap();
    let repo = Repository::new(pool.clone(), root.join("operations"));
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("snapshot-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let note:i32=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\") VALUES('![image](/api/file/object)',1,$1) RETURNING id").bind(owner).fetch_one(pool).await.unwrap();
    let attachment:i32=sqlx::query_scalar("INSERT INTO attachments(name,path,size,type,\"accountId\",\"noteId\") VALUES('object','/api/file/object',5,'application/octet-stream',$1,$2) RETURNING id").bind(owner).bind(note).fetch_one(pool).await.unwrap();
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        repo.root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: files,
        },
    )
    .unwrap();
    for resource in [false, true] {
        let op = repo
            .transfer_export(
                owner.into(),
                &blinko_contract::operations::TransferExportRequest {
                    format: "zip".into(),
                    note_ids: Some(vec![note.into()]),
                },
            )
            .await
            .unwrap();
        let job = blinko_infra::jobs::claim_next_job_for_kinds(
            &mut pool.acquire().await.unwrap(),
            std::time::Duration::from_secs(30),
            &["export.notes".into()],
        )
        .await
        .unwrap()
        .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let table = if resource { "attachments" } else { "notes" };
        let id = if resource { attachment } else { note };
        sqlx::query(&format!("SELECT id FROM {table} WHERE id=$1 FOR UPDATE"))
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let handler = registry.get("export.notes").unwrap();
        let running = tokio::spawn(async move { handler.handle(&job).await });
        let query = if resource {
            "SELECT id FROM attachments WHERE id=ANY%"
        } else {
            "SELECT id FROM notes WHERE id=ANY%"
        };
        let mut waiting = false;
        for _ in 0..100 {
            waiting=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event='transactionid' AND query LIKE $1)").bind(query).fetch_one(pool).await.unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(waiting, "worker reached post-read consistency lock");
        if resource {
            sqlx::query("UPDATE attachments SET name='changed' WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
        } else {
            sqlx::query("UPDATE notes SET content=content||' changed' WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        assert!(running.await.unwrap().is_err());
        let outcome = repo.find(owner.into(), op.id).await.unwrap().unwrap();
        assert_ne!(outcome.state, "succeeded");
        assert!(outcome.artifact.is_none());
        sqlx::query("UPDATE jobs SET state='dead' WHERE id=(SELECT job_id FROM data_operations WHERE id=$1)").bind(op.id).execute(pool).await.unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn external_zip_above_json_limit_and_missing_or_corrupt_sources_have_no_effects() {
    use blinko_core::ports::operations::OperationsRepository;
    use std::io::Write;
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("large-zip-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("large-zip-{}", Uuid::new_v4()));
    let repo = Repository::new(pool.clone(), &root);
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for index in 0..20 {
        zip.start_file(
            format!("notes/{index}.md"),
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        let md = format!(
            "---\nsource_namespace: above-json-limit\nsource_id: \"{index}\"\n---\n{}",
            "x".repeat(450_000)
        );
        zip.write_all(md.as_bytes()).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    assert!(bytes.len() > 8 * 1024 * 1024);
    let preview = repo
        .preflight_format(owner.into(), "zip", &bytes)
        .await
        .unwrap();
    assert_eq!(preview.new_count, 20);
    let operation = repo
        .submit_preview(owner.into(), Uuid::parse_str(&preview.preview_id).unwrap())
        .await
        .unwrap();
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: root.join("files"),
        },
    )
    .unwrap();
    claim(
        pool,
        &registry,
        "import.notes",
        std::time::Duration::from_secs(30),
    )
    .await;
    assert_eq!(
        repo.find(owner.into(), operation.id)
            .await
            .unwrap()
            .unwrap()
            .artifact
            .unwrap()["new_count"],
        20
    );
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("missing.md", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"![missing](assets/missing.png)").unwrap();
    let missing = zip.finish().unwrap().into_inner();
    assert!(
        repo.preflight_format(owner.into(), "zip", &missing)
            .await
            .is_err()
    );
    let mut files =
        std::collections::BTreeMap::from([("assets/data.bin".into(), b"actual".to_vec())]);
    let value = serde_json::json!({"source_namespace":"sha-check","source_id":"one","created_at":"2020-01-01T00:00:00.000000Z","updated_at":"2020-01-01T00:00:00.000000Z","content":"![asset](/api/file/original)","type":1});
    let n = blinko_infra::operations::markdown::parse(
        pool,
        &blinko_infra::operations::markdown::render(&value, value["content"].as_str().unwrap())
            .unwrap(),
    )
    .await
    .unwrap()
    .notes
    .remove(0);
    files.insert(
        "notes/one.md".into(),
        blinko_infra::operations::markdown::render(&value, "![asset](../assets/data.bin)").unwrap(),
    );
    let mut manifest = blinko_infra::operations::archive::Manifest {
        format: "blinko-markdown-v1".into(),
        version: 1,
        notes: vec![blinko_infra::operations::archive::ArchiveNote {
            path: "notes/one.md".into(),
            note: n,
            links: std::collections::BTreeMap::from([(
                "/api/file/original".into(),
                "assets/data.bin".into(),
            )]),
        }],
        assets: vec![blinko_infra::operations::archive::Asset {
            path: "assets/data.bin".into(),
            size: 6,
            sha256: "0".repeat(64),
            name: "data.bin".into(),
            media_type: "application/octet-stream".into(),
        }],
    };
    let damaged = blinko_infra::operations::archive::pack(&manifest, &files).unwrap();
    assert!(
        repo.preflight_format(owner.into(), "zip", &damaged)
            .await
            .is_err()
    );
    use sha2::{Digest, Sha256};
    manifest.assets[0].sha256 = hex::encode(Sha256::digest(b"actual"));
    let valid = blinko_infra::operations::archive::pack(&manifest, &files).unwrap();
    let preview = repo
        .preflight_format(owner.into(), "zip", &valid)
        .await
        .unwrap();
    let operation = repo
        .submit_preview(owner.into(), Uuid::parse_str(&preview.preview_id).unwrap())
        .await
        .unwrap();
    let input: serde_json::Value =
        sqlx::query_scalar("SELECT input FROM data_operations WHERE id=$1")
            .bind(operation.id)
            .fetch_one(pool)
            .await
            .unwrap();
    let staged = root.join(input["archive"]["name"].as_str().unwrap());
    std::fs::write(staged, b"changed compressed source").unwrap();
    let job = blinko_infra::jobs::claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        std::time::Duration::from_secs(30),
        &["import.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        registry
            .get("import.notes")
            .unwrap()
            .handle(&job)
            .await
            .is_err()
    );
    let effects: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM portable_attachment_intents WHERE operation_id=$1",
    )
    .bind(operation.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(effects, 0);
    sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
        .bind(job.id)
        .execute(pool)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(owner)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 20);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn zip_preserves_distinct_original_filenames_for_equal_attachment_bytes() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let root = std::env::temp_dir().join(format!("archive-names-{}", Uuid::new_v4()));
    let files = root.join("files");
    std::fs::create_dir_all(&files).unwrap();
    for name in ["first", "second"] {
        std::fs::write(files.join(name), b"same bytes").unwrap();
    }
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("archive-names-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let note:i32=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\") VALUES('[one](/api/file/first) [two](/api/file/second)',1,$1) RETURNING id").bind(owner).fetch_one(pool).await.unwrap();
    for (path, name, media) in [
        ("/api/file/first", "第一%#.png", "image/png"),
        ("/api/file/second", "second.pdf", "application/pdf"),
    ] {
        sqlx::query("INSERT INTO attachments(name,path,size,type,\"accountId\",\"noteId\") VALUES($1,$2,10,$3,$4,$5)").bind(name).bind(path).bind(media).bind(owner).bind(note).execute(pool).await.unwrap();
    }
    let repo = Repository::new(pool.clone(), root.join("operations"));
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        pool.clone(),
        repo.root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: files,
        },
    )
    .unwrap();
    let bytes = exported(pool, &repo, &registry, owner, vec![note.into()]).await;
    let parsed = blinko_infra::operations::archive::parse(pool, &bytes, 100 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(
        parsed.manifest.assets.len(),
        2,
        "equal bytes with distinct original filenames/media types remain distinct manifest assets"
    );
    assert_eq!(
        parsed
            .manifest
            .assets
            .iter()
            .map(|a| (a.name.as_str(), a.media_type.as_str()))
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([
            ("第一%#.png", "image/png"),
            ("second.pdf", "application/pdf")
        ])
    );
    for asset in &parsed.manifest.assets {
        assert_eq!(&parsed.files[&asset.path], b"same bytes");
    }
    std::fs::remove_dir_all(root).unwrap();
}
