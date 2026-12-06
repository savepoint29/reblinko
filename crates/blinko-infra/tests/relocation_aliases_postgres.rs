use blinko_core::{
    application::attachments::AttachmentService,
    domain::attachment::AttachmentUpload,
    ports::{attachments::AttachmentRepository, storage::StorageKey},
};
use blinko_infra::{
    attachments::PostgresAttachmentRepository, config::AppConfig, postgres::Database,
    storage::LocalStorage,
};
use bytes::Bytes;
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn completed_relocation_aliases_follow_current_identity_and_authorization() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("aliases-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let other: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("other-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("aliases-{}", Uuid::new_v4()));
    let storage = Arc::new(LocalStorage::new(&root, 1024));
    let repo = Arc::new(PostgresAttachmentRepository::new(db.pool().clone()));
    let service = AttachmentService::new(repo.clone(), storage.clone());
    let file = service
        .upload(
            owner.into(),
            &AttachmentUpload {
                name: "literal%23图片.png".into(),
                attachment_type: "image/png".into(),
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
    let notes = blinko_core::application::notes::NoteService::new(Arc::new(
        blinko_infra::notes::PostgresNoteRepository::new(db.pool().clone()),
    ));
    let body = format!(
        "![image]({0}) [link]({0}) [reference][r]\n\n[r]: <{0}>\n\ntext {0} `![code]({0})`",
        file.path
    );
    let note = notes
        .create_with_relations(
            owner.into(),
            &blinko_core::domain::note::NewNote {
                content: body.clone(),
                ..Default::default()
            },
            &blinko_core::domain::note::NoteRelations {
                attachment_paths: vec![file.path.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let moved = service
        .rename_file(owner.into(), file.id, "renamed.png")
        .await
        .unwrap();
    assert_ne!(file.path, moved.path);
    let alias = repo
        .find_readable_by_path(owner.into(), &file.path)
        .await
        .unwrap()
        .expect("completed source path remains readable");
    assert_eq!(alias.path, moved.path);
    assert_eq!(alias.id, file.id);
    assert!(file.path.contains("%23"));
    assert!(
        repo.find_readable_by_path(owner.into(), &file.path.replace("%23", "#"))
            .await
            .unwrap()
            .is_none(),
        "literal percent key must not be decoded into another identity"
    );

    assert!(
        repo.find_readable_by_path(other.into(), &file.path)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo.find_owned_by_path(other.into(), &file.path)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        service
            .content_by_path(other.into(), &file.path)
            .await
            .is_err()
    );
    assert!(
        service
            .content_by_path(owner.into(), &file.path)
            .await
            .is_ok()
    );
    let key = StorageKey::parse(file.path.strip_prefix("/api/file/").unwrap()).unwrap();
    assert!(
        service
            .legacy_content(&file.path, &key, None, None)
            .await
            .is_err()
    );
    assert!(
        service
            .legacy_content(&file.path, &key, Some(owner.into()), None)
            .await
            .is_ok()
    );
    let twice = service
        .rename_file(owner.into(), file.id, "again.png")
        .await
        .unwrap();
    assert_eq!(
        repo.find_owned_by_path(owner.into(), &file.path)
            .await
            .unwrap()
            .unwrap()
            .path,
        twice.path
    );
    // Saving an editor's unchanged old reference still associates the same object.
    let edited = format!("concurrent edit\n{body}");
    let saved = notes
        .update_with_relations(
            owner.into(),
            note.id,
            &blinko_core::domain::note::NotePatch {
                content: Some(edited.clone()),
                ..Default::default()
            },
            &blinko_core::domain::note::NoteRelations {
                attachment_paths: vec![file.path.clone(), twice.path.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(saved.content, edited);
    sqlx::query("INSERT INTO \"noteInternalShare\"(\"noteId\",\"accountId\") VALUES($1,$2)")
        .bind(note.id as i32)
        .bind(other)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        service
            .content_by_path(other.into(), &file.path)
            .await
            .is_ok()
    );
    notes
        .update_with_relations(
            other.into(),
            note.id,
            &blinko_core::domain::note::NotePatch::default(),
            &blinko_core::domain::note::NoteRelations {
                attachment_paths: vec![file.path.clone()],
                ..Default::default()
            },
        )
        .await
        .expect("shared editor may retain old references already attached to this note");
    sqlx::query("DELETE FROM \"noteInternalShare\" WHERE \"noteId\"=$1 AND \"accountId\"=$2")
        .bind(note.id as i32)
        .bind(other)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        service
            .content_by_path(other.into(), &file.path)
            .await
            .is_err()
    );
    // ZIP exports must bundle current bytes even while Markdown retains aliases.
    use blinko_core::ports::operations::OperationsRepository;
    let operations_root = root.join("operations");
    let operations = blinko_infra::operations::Repository::new(db.pool().clone(), &operations_root);
    let mut registry = blinko_infra::worker::JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        db.pool().clone(),
        operations_root,
        blinko_infra::operations::backup::BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: root.clone(),
        },
    )
    .unwrap();
    let export = operations
        .transfer_export(
            owner.into(),
            &blinko_contract::operations::TransferExportRequest {
                format: "zip".into(),
                note_ids: Some(vec![note.id]),
            },
        )
        .await
        .unwrap();
    let job = blinko_infra::jobs::claim_next_job_for_kinds(
        &mut db.pool().acquire().await.unwrap(),
        std::time::Duration::from_secs(30),
        &["export.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    registry
        .get("export.notes")
        .unwrap()
        .handle(&job)
        .await
        .expect("export historical paths using current object bytes");
    let export = operations
        .find(owner.into(), export.id)
        .await
        .unwrap()
        .unwrap();
    let (artifact, _) = operations.download(&export).await.unwrap();
    let archive = blinko_infra::operations::archive::parse(
        db.pool(),
        &std::fs::read(artifact).unwrap(),
        1024 * 1024,
    )
    .await
    .unwrap();
    assert_eq!(archive.manifest.assets.len(), 1);
    assert_eq!(archive.files[&archive.manifest.assets[0].path], b"safe");
    assert!(
        archive.batch.notes[0]
            .note
            .content
            .contains(&format!("`![code]({})`", file.path))
    );
    use blinko_core::ports::share::ShareRepository;
    let shares = blinko_infra::share::PostgresShareRepository::new(db.pool().clone());
    let shared = shares
        .share_owned(
            owner.into(),
            note.id,
            &blinko_core::domain::share::ShareNoteRequest {
                password: Some("123456".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    let share_key = shared.share_encrypted_url.as_deref().unwrap();
    let ticket = shares
        .public_admit(share_key, Some("123456"), None)
        .await
        .unwrap();
    let detail = shares
        .public_session_detail(share_key, &ticket)
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(detail.note.content, edited);
    assert!(detail.attachments[0].alias_paths.contains(&file.path));
    assert!(detail.attachments[0].alias_paths.contains(&moved.path));
    assert!(
        shares
            .public_session_access(share_key, &ticket, Some(file.id))
            .await
            .is_ok()
    );
    shares
        .share_owned(
            owner.into(),
            note.id,
            &blinko_core::domain::share::ShareNoteRequest {
                is_cancel: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        shares
            .public_session_access(share_key, &ticket, Some(file.id))
            .await
            .is_err()
    );
    // Historical identity is reserved even though the old object no longer exists.
    assert!(sqlx::query("INSERT INTO attachments(name,path,size,type,\"accountId\",\"storageState\",\"updatedAt\") VALUES('steal',$1,4,'image/png',$2,'pending',now())").bind(&file.path).bind(other).execute(db.pool()).await.is_err());
    service.delete(owner.into(), file.id).await.unwrap();
    assert!(
        repo.find_access_by_path(&file.path)
            .await
            .unwrap()
            .is_none()
    );
    assert!(repo.path_has_any_record(&file.path).await.unwrap());
    assert!(
        service
            .content_by_path(owner.into(), &file.path)
            .await
            .is_err()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn zip_exact_literal_separators_and_aliases_do_not_select_prefix_objects() {
    use blinko_core::ports::{
        operations::OperationsRepository,
        storage::{ObjectStorage, StoragePutOptions},
    };
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("literal-{}", Uuid::new_v4()))
        .fetch_one(db.pool())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("literal-{}", Uuid::new_v4()));
    let storage = Arc::new(LocalStorage::new(root.join("files"), 1024));
    let attachments = Arc::new(PostgresAttachmentRepository::new(db.pool().clone()));
    let service = AttachmentService::new(attachments, storage.clone());
    let operations =
        blinko_infra::operations::Repository::new(db.pool().clone(), root.join("operations"));
    let mut registry = blinko_infra::worker::JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        db.pool().clone(),
        root.join("operations"),
        blinko_infra::operations::backup::BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: root.join("files"),
        },
    )
    .unwrap();
    for (index, separator) in ["#", "?"].into_iter().enumerate() {
        let prefix = format!("/api/file/literal-{index}");
        let literal = format!("{prefix}{separator}tail%23.bin");
        let mut attachment = 0;
        for (path, data) in [
            (&prefix, b"trap".as_slice()),
            (&literal, b"exact".as_slice()),
        ] {
            let key = storage.key_for_path(path).unwrap();
            let bytes = Bytes::copy_from_slice(data);
            storage
                .put(
                    &key,
                    Box::pin(futures_util::stream::once(async move { Ok(bytes) })),
                    StoragePutOptions {
                        expected_size: Some(data.len() as u64),
                    },
                )
                .await
                .unwrap();
            let id:i32=sqlx::query_scalar("INSERT INTO attachments(name,path,size,type,\"accountId\",\"storageState\",\"updatedAt\") VALUES('literal',$1,$2::text::numeric,'application/octet-stream',$3,'ready',now()) RETURNING id").bind(path).bind(data.len().to_string()).bind(owner).fetch_one(db.pool()).await.unwrap();
            if path == &literal {
                attachment = id;
            }
        }
        let body = format!(
            "![exact]({literal}) [reference][r]\n\n[r]: <{literal}>\n\n`[code]({literal})`"
        );
        let note: i32 = sqlx::query_scalar(
            "INSERT INTO notes(content,type,\"accountId\") VALUES($1,1,$2) RETURNING id",
        )
        .bind(&body)
        .bind(owner)
        .fetch_one(db.pool())
        .await
        .unwrap();
        for moved in [false, true] {
            if moved {
                service
                    .rename_file(
                        owner.into(),
                        attachment.into(),
                        &format!("moved-{index}.bin"),
                    )
                    .await
                    .unwrap();
            }
            let export = operations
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
                &mut db.pool().acquire().await.unwrap(),
                std::time::Duration::from_secs(30),
                &["export.notes".into()],
            )
            .await
            .unwrap()
            .unwrap();
            registry
                .get("export.notes")
                .unwrap()
                .handle(&job)
                .await
                .unwrap();
            let export = operations
                .find(owner.into(), export.id)
                .await
                .unwrap()
                .unwrap();
            let (artifact, _) = operations.download(&export).await.unwrap();
            let parsed = blinko_infra::operations::archive::parse(
                db.pool(),
                &std::fs::read(artifact).unwrap(),
                1024 * 1024,
            )
            .await
            .unwrap();
            assert_eq!(parsed.manifest.assets.len(), 1);
            assert_eq!(
                parsed.files[&parsed.manifest.assets[0].path], b"exact",
                "full literal key must beat prefix object, moved={moved}"
            );
            let exported = &parsed.manifest.notes[0];
            assert!(
                exported.links.keys().all(|path| !path.contains(['#', '?'])),
                "literal separators must not become URI suffixes on reimport"
            );
            assert!(
                exported
                    .note
                    .note
                    .content
                    .contains(&format!("`[code]({literal})`"))
            );
            let current: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=$1")
                .bind(note)
                .fetch_one(db.pool())
                .await
                .unwrap();
            assert_eq!(current, body);
        }
    }
    // With a URI suffix and no complete exact identity, retain the existing
    // ambiguity guard between literal-percent and once-decoded base paths.
    for path in ["/api/file/ambiguous%23tail", "/api/file/ambiguous#tail"] {
        let key = storage.key_for_path(path).unwrap();
        storage
            .put(
                &key,
                Box::pin(futures_util::stream::once(async {
                    Ok(Bytes::from_static(b"ambiguous"))
                })),
                StoragePutOptions {
                    expected_size: Some(9),
                },
            )
            .await
            .unwrap();
        sqlx::query("INSERT INTO attachments(name,path,size,type,\"accountId\",\"storageState\",\"updatedAt\") VALUES('ambiguous',$1,9,'application/octet-stream',$2,'ready',now())").bind(path).bind(owner).execute(db.pool()).await.unwrap();
    }
    let note:i32=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\") VALUES('[link](/api/file/ambiguous%23tail#page)',1,$1) RETURNING id").bind(owner).fetch_one(db.pool()).await.unwrap();
    operations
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
        &mut db.pool().acquire().await.unwrap(),
        std::time::Duration::from_secs(30),
        &["export.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        registry
            .get("export.notes")
            .unwrap()
            .handle(&job)
            .await
            .is_err(),
        "URI fallback must reject conflicting raw and once-decoded base identities"
    );
    std::fs::remove_dir_all(root).unwrap();
}
