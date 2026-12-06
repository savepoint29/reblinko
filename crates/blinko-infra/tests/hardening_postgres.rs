use blinko_core::application::attachments::AttachmentService;
use blinko_infra::{
    attachments::PostgresAttachmentRepository, config::AppConfig, postgres::Database,
    storage::LocalStorage,
};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn folder_creation_persists_actual_marker() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("folder-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("p85-folder-{}", Uuid::new_v4()));
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(db.pool().clone())),
        Arc::new(LocalStorage::new(&root, 1024)),
    );
    service
        .create_folder(owner.into(), "空文件夹", None)
        .await
        .unwrap();
    assert!(
        root.join("空文件夹/.folder").is_file(),
        "ready folder must have an actual marker"
    );
    assert_eq!(
        std::fs::metadata(root.join("空文件夹/.folder"))
            .unwrap()
            .len(),
        0
    );
    std::fs::remove_file(root.join("空文件夹/.folder")).unwrap();
    let storage = LocalStorage::new(&root, 1024);
    let report =
        blinko_infra::attachments::repair::repair_folder_markers(db.pool(), &storage, true)
            .await
            .unwrap();
    assert_eq!(report.missing, 1);
    assert!(!root.join("空文件夹/.folder").exists());
    let report =
        blinko_infra::attachments::repair::repair_folder_markers(db.pool(), &storage, false)
            .await
            .unwrap();
    assert_eq!(report.missing, 1);
    assert_eq!(
        blinko_infra::attachments::repair::repair_folder_markers(db.pool(), &storage, false)
            .await
            .unwrap()
            .missing,
        0
    );
    std::fs::write(root.join("空文件夹/.folder"), b"protect existing bytes").unwrap();
    assert!(
        blinko_infra::attachments::repair::repair_folder_markers(db.pool(), &storage, false)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(root.join("空文件夹/.folder")).unwrap(),
        b"protect existing bytes"
    );
    sqlx::query("DELETE FROM attachments WHERE \"accountId\"=$1")
        .bind(owner)
        .execute(db.pool())
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn failed_tag_index_rolls_back_note_history_and_jobs() {
    use blinko_core::{
        application::notes::NoteService,
        domain::note::{NewNote, NotePatch},
    };
    use blinko_infra::notes::PostgresNoteRepository;
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("atomic-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let service = NoteService::new(Arc::new(PostgresNoteRepository::new(db.pool().clone())));
    let note = service
        .create(
            owner.into(),
            &NewNote {
                content: "before #stable".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    sqlx::raw_sql("CREATE OR REPLACE FUNCTION p85_tag_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.name='p85_fail' THEN RAISE EXCEPTION 'injected tag failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER p85_tag_fault BEFORE INSERT ON tag FOR EACH ROW EXECUTE FUNCTION p85_tag_fault();").execute(db.pool()).await.unwrap();
    let result = service
        .update(
            owner.into(),
            note.id,
            &NotePatch {
                content: Some("after #p85_fail".into()),
                ..Default::default()
            },
        )
        .await;
    sqlx::raw_sql("DROP TRIGGER p85_tag_fault ON tag; DROP FUNCTION p85_tag_fault();")
        .execute(db.pool())
        .await
        .unwrap();
    assert!(result.is_err());
    assert_eq!(
        service.detail(owner.into(), note.id).await.unwrap().content,
        "before #stable",
        "failed relation work must roll back the original save"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM \"noteHistory\" WHERE \"noteId\"=$1")
        .bind(note.id as i32)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn save_relations_and_outbox_roll_back_at_each_failure_stage() {
    use blinko_core::{
        application::notes::NoteService,
        domain::{
            attachment::AttachmentUpload,
            note::{NewNote, NotePatch, NoteRelations},
        },
    };
    use blinko_infra::{
        notes::PostgresNoteRepository,
        webhook::{load_webhook_config, update_webhook_config},
    };
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("save-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
    let service = NoteService::new(Arc::new(PostgresNoteRepository::new(pool.clone())));
    let previous = load_webhook_config(pool).await.unwrap();
    update_webhook_config(
        pool,
        Some("http://127.0.0.1:1/p85-fixture".into()),
        Some("p85-save-fixture-secret".into()),
        true,
    )
    .await
    .unwrap();
    let target = service
        .create(
            owner.into(),
            &NewNote {
                content: "ref target".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let note = service
        .create_with_relations(
            owner.into(),
            &NewNote {
                content: "original #old".into(),
                ..Default::default()
            },
            &NoteRelations {
                references: Some(vec![target.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("p85-save-{}", Uuid::new_v4()));
    let attachments = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(pool.clone())),
        Arc::new(LocalStorage::new(&root, 1024)),
    );
    let file = attachments
        .upload(
            owner.into(),
            &AttachmentUpload {
                name: "owned.txt".into(),
                attachment_type: "text/plain".into(),
                note_id: None,
                expected_size: Some(4),
                metadata: None,
            },
            Box::pin(futures_util::stream::once(async {
                Ok(bytes::Bytes::from_static(b"data"))
            })),
        )
        .await
        .unwrap();
    for table in ["tag", "noteReference", "attachments", "jobs"] {
        let before = save_snapshot(pool, note.id as i32).await;
        let event = if table == "attachments" {
            "UPDATE"
        } else {
            "INSERT"
        };
        let sql = format!(
            "CREATE FUNCTION p85_save_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected save failure'; END $$; CREATE TRIGGER p85_save_fault BEFORE {event} ON \"{table}\" FOR EACH ROW EXECUTE FUNCTION p85_save_fault();"
        );
        sqlx::raw_sql(&sql).execute(pool).await.unwrap();
        let result = service
            .update_with_relations(
                owner.into(),
                note.id,
                &NotePatch {
                    content: Some("changed #new".into()),
                    ..Default::default()
                },
                &NoteRelations {
                    references: Some(vec![target.id, target.id]),
                    attachment_paths: vec![file.path.clone(), file.path.clone()],
                },
            )
            .await;
        sqlx::raw_sql(&format!(
            "DROP TRIGGER p85_save_fault ON \"{table}\"; DROP FUNCTION p85_save_fault();"
        ))
        .execute(pool)
        .await
        .unwrap();
        assert!(result.is_err(), "fault at {table}");
        assert_eq!(
            save_snapshot(pool, note.id as i32).await,
            before,
            "rollback at {table}"
        );
    }
    service
        .update_with_relations(
            owner.into(),
            note.id,
            &NotePatch {
                content: Some("committed #new".into()),
                ..Default::default()
            },
            &NoteRelations {
                references: Some(vec![target.id, target.id]),
                attachment_paths: vec![file.path.clone()],
            },
        )
        .await
        .unwrap();
    let links: i64 =
        sqlx::query_scalar(r#"SELECT count(*) FROM "noteReference" WHERE "fromNoteId"=$1"#)
            .bind(note.id as i32)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(links, 1);
    let linked: Option<i32> = sqlx::query_scalar(r#"SELECT "noteId" FROM attachments WHERE id=$1"#)
        .bind(file.id as i32)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(linked, Some(note.id as i32));
    // A nonexistent or foreign relation must fail the entire save, not be ignored.
    let before = save_snapshot(pool, note.id as i32).await;
    assert!(
        service
            .update_with_relations(
                owner.into(),
                note.id,
                &NotePatch {
                    content: Some("must roll back".into()),
                    ..Default::default()
                },
                &NoteRelations {
                    attachment_paths: vec!["/api/file/absent".into()],
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    assert_eq!(save_snapshot(pool, note.id as i32).await, before);
    sqlx::query("UPDATE webhook_config SET endpoint=$1,secret=$2,enabled=$3 WHERE id=1")
        .bind(previous.endpoint)
        .bind(previous.secret)
        .bind(previous.enabled)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(r#"DELETE FROM attachments WHERE "accountId"=$1"#)
        .bind(owner)
        .execute(pool)
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
async fn save_snapshot(pool: &sqlx::PgPool, note: i32) -> serde_json::Value {
    sqlx::query_scalar(r#"SELECT jsonb_build_object('content',n.content,'history',(SELECT count(*) FROM "noteHistory" WHERE "noteId"=n.id),'tags',(SELECT array_agg("tagId" ORDER BY "tagId") FROM "tagsToNote" WHERE "noteId"=n.id),'refs',(SELECT array_agg("toNoteId" ORDER BY "toNoteId") FROM "noteReference" WHERE "fromNoteId"=n.id),'attachments',(SELECT array_agg(id ORDER BY id) FROM attachments WHERE "noteId"=n.id),'jobs',(SELECT count(*) FROM jobs),'deliveries',(SELECT count(*) FROM webhook_deliveries)) FROM notes n WHERE n.id=$1"#).bind(note).fetch_one(pool).await.unwrap()
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn concurrent_note_creates_share_one_tag_hierarchy() {
    use blinko_core::{application::notes::NoteService, domain::note::NewNote};
    use blinko_infra::notes::PostgresNoteRepository;
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("concurrent-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let service = NoteService::new(Arc::new(PostgresNoteRepository::new(db.pool().clone())));
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..12 {
        let s = service.clone();
        tasks.spawn(async move {
            s.create(
                owner.into(),
                &NewNote {
                    content: format!("note {i} #common/child #common/child"),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        });
    }
    while let Some(r) = tasks.join_next().await {
        r.unwrap();
    }
    let tags: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM tag WHERE "accountId"=$1"#)
        .bind(owner)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(tags, 2);
    let links:i64=sqlx::query_scalar(r#"SELECT count(*) FROM "tagsToNote" r JOIN notes n ON n.id=r."noteId" WHERE n."accountId"=$1"#).bind(owner).fetch_one(db.pool()).await.unwrap();
    assert_eq!(links, 24);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with CREATE DATABASE permission"]
async fn p8_legacy_upgrade_merges_root_and_descendant_tags_without_losing_links() {
    let original = std::env::var("TEST_DATABASE_URL").unwrap();
    let mut url = url::Url::parse(&original).unwrap();
    url.set_path("/postgres");
    let admin = sqlx::PgPool::connect(url.as_str()).await.unwrap();
    let name = format!("p85_upgrade_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    url.set_path(&format!("/{name}"));
    let db = Database::connect(&AppConfig::for_test(url.as_str()))
        .await
        .unwrap();
    let pool = db.pool();
    let mut old = sqlx::migrate::Migrator::new(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"),
    )
    .await
    .unwrap();
    old.migrations.to_mut().retain(|m| m.version <= 15);
    old.run(pool).await.unwrap();
    sqlx::query("ALTER TABLE tag ALTER COLUMN parent DROP NOT NULL")
        .execute(pool)
        .await
        .unwrap();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name) VALUES('upgrade-owner') RETURNING id")
            .fetch_one(pool)
            .await
            .unwrap();
    let note: i32 = sqlx::query_scalar(
        r#"INSERT INTO notes(content,"accountId") VALUES('old #root/child',$1) RETURNING id"#,
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut roots = Vec::new();
    let mut children = Vec::new();
    for parent in [None, Some(0)] {
        let root: i32 = sqlx::query_scalar(
            r#"INSERT INTO tag(name,parent,"accountId",icon) VALUES('root',$1,$2,$3) RETURNING id"#,
        )
        .bind(parent)
        .bind(owner)
        .bind(if parent.is_none() { "" } else { "kept-icon" })
        .fetch_one(pool)
        .await
        .unwrap();
        roots.push(root);
        let child: i32 = sqlx::query_scalar(
            r#"INSERT INTO tag(name,parent,"accountId") VALUES('child',$1,$2) RETURNING id"#,
        )
        .bind(root)
        .bind(owner)
        .fetch_one(pool)
        .await
        .unwrap();
        children.push(child);
        for tag in [root, child] {
            sqlx::query(r#"INSERT INTO "tagsToNote"("noteId","tagId") VALUES($1,$2)"#)
                .bind(note)
                .bind(tag)
                .execute(pool)
                .await
                .unwrap();
        }
    }
    // A pre-snapshot pending event cannot safely inherit a rotated key at upgrade.
    let legacy_event = Uuid::new_v4();
    let legacy_job: i64 = sqlx::query_scalar(
        "INSERT INTO jobs(kind,payload) VALUES('webhook.delivery',$1) RETURNING id",
    )
    .bind(serde_json::json!({"event_id":legacy_event.to_string()}))
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO webhook_deliveries(event_id,job_id,webhook_type,activity_type,endpoint) VALUES($1,$2,'create','blinko.note.create','http://127.0.0.1:1/old')").bind(legacy_event).bind(legacy_job).execute(pool).await.unwrap();
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let quarantined:(String,String)=sqlx::query_as("SELECT d.status,j.state FROM webhook_deliveries d JOIN jobs j ON j.id=d.job_id WHERE d.event_id=$1").bind(legacy_event).fetch_one(pool).await.unwrap();
    assert_eq!(quarantined, ("permanent_failed".into(), "dead".into()));
    let tags: i64 = sqlx::query_scalar("SELECT count(*) FROM tag")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(tags, 2);
    let links: Vec<i32> = sqlx::query_scalar(
        r#"SELECT "tagId" FROM "tagsToNote" WHERE "noteId"=$1 ORDER BY "tagId""#,
    )
    .bind(note)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(links, vec![roots[0], children[0]]);
    let icon: String = sqlx::query_scalar("SELECT icon FROM tag WHERE id=$1")
        .bind(roots[0])
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(icon, "kept-icon");
    let nulls: i64 = sqlx::query_scalar("SELECT count(*) FROM tag WHERE parent IS NULL")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(nulls, 0);
    assert!(
        sqlx::query(r#"INSERT INTO tag(name,parent,"accountId") VALUES('root',0,$1)"#)
            .bind(owner)
            .execute(pool)
            .await
            .is_err()
    );
    let mappings: i64 = sqlx::query_scalar("SELECT count(*) FROM tag_merge_history")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(mappings, 2);
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn interrupted_relocation_recovers_after_restart_and_fences_mutations() {
    use blinko_core::{
        domain::attachment::AttachmentUpload,
        ports::storage::{ObjectStorage, StorageKey},
    };
    use bytes::Bytes;
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("move-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("p85-move-{}", Uuid::new_v4()));
    let storage = Arc::new(LocalStorage::new(&root, 1024));
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(db.pool().clone())),
        storage.clone(),
    );
    let file = service
        .upload(
            owner.into(),
            &AttachmentUpload {
                name: "source.bin".into(),
                attachment_type: "application/octet-stream".into(),
                expected_size: Some(4),
                note_id: None,
                metadata: None,
            },
            Box::pin(futures_util::stream::once(async {
                Ok(Bytes::from_static(b"safe"))
            })),
        )
        .await
        .unwrap();
    sqlx::query("CREATE FUNCTION p85_reject_location() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.path LIKE '%p85-renamed.bin' THEN RAISE EXCEPTION 'injected catalog publication failure'; END IF; RETURN NEW; END $$").execute(db.pool()).await.unwrap();
    sqlx::query("CREATE TRIGGER p85_reject_location BEFORE UPDATE ON attachments FOR EACH ROW EXECUTE FUNCTION p85_reject_location()").execute(db.pool()).await.unwrap();
    assert!(
        service
            .rename_file(owner.into(), file.id, "p85-renamed.bin")
            .await
            .is_err()
    );
    let aliases: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM file_operations WHERE attachment_id=$1 AND state='completed'",
    )
    .bind(file.id as i32)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(aliases, 0, "failed publication must not publish an alias");
    let pending_target: String = sqlx::query_scalar(
        "SELECT target_path FROM file_operations WHERE attachment_id=$1 AND state='pending'",
    )
    .bind(file.id as i32)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let pending_key =
        StorageKey::parse(pending_target.strip_prefix("/api/file/").unwrap()).unwrap();
    assert!(
        service
            .legacy_content(&pending_target, &pending_key, Some(owner.into()), None)
            .await
            .is_err(),
        "unpublished destination must not bypass catalog authorization through raw fallback"
    );
    let current = service.metadata(owner.into(), file.id).await.unwrap();
    assert_eq!(current.path, file.path);
    let source = StorageKey::parse(file.path.strip_prefix("/api/file/").unwrap()).unwrap();
    assert!(!storage.exists(&source).await.unwrap());
    assert!(service.delete(owner.into(), file.id).await.is_err());
    assert!(
        service
            .rename_file(owner.into(), file.id, "another.bin")
            .await
            .is_err()
    );
    let pending = blinko_infra::attachments::relocation::recover(db.pool(), storage.as_ref(), true)
        .await
        .unwrap();
    assert_eq!(pending, 1);
    sqlx::raw_sql(
        "DROP TRIGGER p85_reject_location ON attachments; DROP FUNCTION p85_reject_location()",
    )
    .execute(db.pool())
    .await
    .unwrap();
    drop(service);
    drop(storage);
    // New service and storage instances model process restart; intent is solely in PostgreSQL.
    let storage = Arc::new(LocalStorage::new(&root, 1024));
    assert_eq!(
        blinko_infra::attachments::relocation::recover(db.pool(), storage.as_ref(), false)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        blinko_infra::attachments::relocation::recover(db.pool(), storage.as_ref(), false)
            .await
            .unwrap(),
        0
    );
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(db.pool().clone())),
        storage.clone(),
    );
    let moved = service.metadata(owner.into(), file.id).await.unwrap();
    assert!(moved.path.ends_with("p85-renamed.bin"));
    // Recovery publishes historical path identity in the same catalog transaction.
    assert!(
        service
            .content_by_path(owner.into(), &file.path)
            .await
            .is_ok()
    );
    let alias = blinko_core::ports::attachments::AttachmentRepository::find_owned_by_path(
        &PostgresAttachmentRepository::new(db.pool().clone()),
        owner.into(),
        &file.path,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(alias.id, moved.id);
    assert_eq!(alias.path, moved.path);

    let target = StorageKey::parse(moved.path.strip_prefix("/api/file/").unwrap()).unwrap();
    assert_eq!(storage.metadata(&target).await.unwrap().size, 4);
    // Collision must not overwrite bytes or publish a different catalog path.
    let collision =
        StorageKey::parse(target.as_str().replace("p85-renamed.bin", "collision.bin")).unwrap();
    storage
        .put(
            &collision,
            Box::pin(futures_util::stream::once(async {
                Ok(Bytes::from_static(b"other"))
            })),
            Default::default(),
        )
        .await
        .unwrap();
    assert!(
        service
            .rename_file(owner.into(), file.id, "collision.bin")
            .await
            .is_err()
    );
    assert_eq!(
        service.metadata(owner.into(), file.id).await.unwrap().path,
        moved.path
    );
    storage.delete(&target).await.unwrap();
    assert!(
        service
            .move_files(owner.into(), &[file.id], "missing-source")
            .await
            .is_err()
    );
    assert_eq!(
        service.metadata(owner.into(), file.id).await.unwrap().path,
        moved.path
    );
    sqlx::query("DELETE FROM attachments WHERE id=$1")
        .bind(file.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn recovery_checks_bytes_reconciles_two_names_and_serializes_destinations() {
    use blinko_core::{
        domain::attachment::AttachmentUpload,
        ports::storage::{ObjectStorage, StorageKey},
    };
    use sha2::{Digest, Sha256};
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("recover-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("p85-recover-{}", Uuid::new_v4()));
    let storage = Arc::new(LocalStorage::new(&root, 1024));
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(db.pool().clone())),
        storage.clone(),
    );
    let upload = AttachmentUpload {
        name: "source.bin".into(),
        attachment_type: "application/octet-stream".into(),
        expected_size: Some(4),
        note_id: None,
        metadata: None,
    };
    let file = service
        .upload(
            owner.into(),
            &upload,
            Box::pin(futures_util::stream::once(async {
                Ok(bytes::Bytes::from_static(b"safe"))
            })),
        )
        .await
        .unwrap();
    let source = StorageKey::parse(file.path.strip_prefix("/api/file/").unwrap()).unwrap();
    let target = StorageKey::parse("uploads/recovered.bin").unwrap();
    let intent = Uuid::new_v4();
    sqlx::query("INSERT INTO file_operations(id,attachment_id,account_id,source_path,target_path,target_name,target_prefix,target_depth,sha256,size) VALUES($1,$2,$3,$4,'/api/file/uploads/recovered.bin','recovered.bin','uploads',1,$5,4)")
        .bind(intent).bind(file.id as i32).bind(owner).bind(&file.path).bind(hex::encode(Sha256::digest(b"safe"))).execute(db.pool()).await.unwrap();
    // Crash immediately after intent commit: wrong target bytes must never be accepted.
    std::fs::write(root.join(target.as_str()), b"evil").unwrap();
    assert!(
        blinko_infra::attachments::relocation::recover(db.pool(), storage.as_ref(), false)
            .await
            .is_err()
    );
    assert!(storage.exists(&source).await.unwrap());
    assert_eq!(
        service.metadata(owner.into(), file.id).await.unwrap().path,
        file.path
    );
    std::fs::remove_file(root.join(target.as_str())).unwrap();
    // Crash after atomic no-replace publication, before removing the old name.
    std::fs::hard_link(root.join(source.as_str()), root.join(target.as_str())).unwrap();
    assert_eq!(
        blinko_infra::attachments::relocation::recover(db.pool(), storage.as_ref(), false)
            .await
            .unwrap(),
        1
    );
    assert!(!storage.exists(&source).await.unwrap());
    assert_eq!(std::fs::read(root.join(target.as_str())).unwrap(), b"safe");
    let second = service
        .upload(
            owner.into(),
            &upload,
            Box::pin(futures_util::stream::once(async {
                Ok(bytes::Bytes::from_static(b"safe"))
            })),
        )
        .await
        .unwrap();
    let (one, two) = tokio::join!(
        service.rename_file(owner.into(), file.id, "concurrent.bin"),
        service.rename_file(owner.into(), second.id, "concurrent.bin")
    );
    assert_eq!(usize::from(one.is_ok()) + usize::from(two.is_ok()), 1);
    assert_eq!(
        std::fs::read(root.join("uploads/concurrent.bin")).unwrap(),
        b"safe"
    );
    sqlx::query("DELETE FROM attachments WHERE id=ANY($1)")
        .bind(vec![file.id as i32, second.id as i32])
        .execute(db.pool())
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
