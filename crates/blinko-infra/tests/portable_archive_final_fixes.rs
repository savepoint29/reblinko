use blinko_core::ports::{operations::OperationsRepository, storage::ObjectStorage};
use blinko_infra::{
    config::AppConfig,
    jobs::{claim_next_job_for_kinds, mark_job_succeeded},
    operations::{Repository, archive, backup::BackupConfig, markdown},
    postgres::Database,
    storage::LiveStorage,
    worker::JobHandlerRegistry,
};
use std::{io::Write, sync::Arc, time::Duration};
use uuid::Uuid;

async fn fixture() -> (
    Database,
    Repository,
    i32,
    JobHandlerRegistry,
    Arc<LiveStorage>,
) {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let root = std::env::temp_dir().join(format!("archive-final-{}", Uuid::new_v4()));
    std::fs::create_dir_all(root.join("files")).unwrap();
    let repo = Repository::new(pool.clone(), &root);
    let owner = new_owner(pool).await;
    blinko_infra::storage::set_default(pool, None)
        .await
        .unwrap();
    let live = LiveStorage::new(
        pool.clone(),
        root.join("files").to_string_lossy().into_owned(),
        100 * 1024 * 1024,
    )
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
    blinko_infra::attachment_jobs::register_attachment_job_handlers(
        &mut registry,
        pool.clone(),
        live.clone(),
    )
    .unwrap();
    (db, repo, owner, registry, live)
}
async fn enable_minio(pool: &sqlx::PgPool) {
    use blinko_infra::storage::{S3Profile, save_profile, set_default};
    save_profile(
        pool,
        &S3Profile {
            id: "final-fixes-minio".into(),
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "blinko-p10-contract".into(),
            region: "us-east-1".into(),
            access_key_id: "minioadmin".into(),
            secret_access_key: "minioadmin".into(),
            upload_prefix: format!("final-fixes-{}", Uuid::new_v4()),
            r2: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    set_default(pool, Some("final-fixes-minio")).await.unwrap();
}
async fn new_owner(pool: &sqlx::PgPool) -> i32 {
    sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("archive-final-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap()
}
fn external(body: &str, assets: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file(
        "a.md",
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    write!(zip, "---\nsource_namespace: final-fixes\nsource_id: original\ncreated_at: '2020-01-02T03:04:05Z'\nupdated_at: '2020-01-02T03:04:05Z'\n---\n{body}").unwrap();
    for (path, bytes) in assets {
        zip.start_file(
            *path,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
async fn run(pool: &sqlx::PgPool, registry: &JobHandlerRegistry, kind: &str) {
    let job = claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        Duration::from_secs(120),
        &[kind.into()],
    )
    .await
    .unwrap()
    .unwrap();
    registry.get(kind).unwrap().handle(&job).await.unwrap();
    mark_job_succeeded(&mut pool.acquire().await.unwrap(), job.lease())
        .await
        .unwrap();
}
async fn import(
    pool: &sqlx::PgPool,
    repo: &Repository,
    registry: &JobHandlerRegistry,
    owner: i32,
    bytes: &[u8],
) -> i32 {
    let p = repo
        .preflight_format(owner.into(), "zip", bytes)
        .await
        .unwrap();
    assert_eq!(p.new_count, 1);
    let op = repo
        .submit_preview(owner.into(), Uuid::parse_str(&p.preview_id).unwrap())
        .await
        .unwrap();
    run(pool, registry, "import.notes").await;
    assert_eq!(
        repo.find(owner.into(), op.id).await.unwrap().unwrap().state,
        "succeeded"
    );
    sqlx::query_scalar("SELECT id FROM notes WHERE \"accountId\"=$1")
        .bind(owner)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn attachment_uri_suffixes_survive_external_import_native_export_and_reimport() {
    for remote in [false, true] {
        suffix_roundtrip(remote).await;
    }
}
async fn suffix_roundtrip(remote: bool) {
    let (db, repo, owner, registry, _) = fixture().await;
    if remote {
        enable_minio(db.pool()).await;
    }
    let body = "text manual.pdf#page=3 `![code](manual.pdf#page=3)`\n[chapter](manual.pdf#page=3 \"title ](manual.pdf#page=9\")\n![svg](vector.svg#icon)\n[media](clip.mp4#t=10,20)\n[query](manual.pdf?download=1&view=fit#page=4)\n[literal](literal%23%3F%2525.bin?mode=inline#part)\n[escaped](manual.pdf#part\\))\n[angle](<manual.pdf?x=space value\\&copy;=literal#part)>)\n[bare-space](manual.pdf?label=a&#32;b)\n[bare-tab](manual.pdf?label=a&#9;b)\n[bare-newline](manual.pdf?label=a&#10;b)\n[angle-newline](<manual.pdf?label=a&#10;b>)\n[whitespace-ref][w]\n[reference][r]\n\n[w]: manual.pdf?label=a&#32;b\n[r]: <manual.pdf#page=5>\n";
    let bytes = external(
        body,
        &[
            ("manual.pdf", b"pdf"),
            ("vector.svg", b"svg"),
            ("clip.mp4", b"media"),
            ("literal#?%25.bin", b"literal"),
        ],
    );
    let id = import(db.pool(), &repo, &registry, owner, &bytes).await;
    let target: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=$1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    let expected_suffixes = [
        "#page=3",
        "#icon",
        "#t=10,20",
        "?download=1&view=fit#page=4",
        "?mode=inline#part",
        "#part)",
        "?x=space value&copy;=literal#part)",
        "?label=a b",
        "?label=a\tb",
        "?label=a\nb",
        "?label=a\nb",
        "?label=a b",
        "#page=5",
    ];
    let suffixes = |body: &str| {
        markdown::links(body)
            .unwrap()
            .into_iter()
            .map(|(_, d)| {
                let i = d.find(['?', '#']).unwrap_or(d.len());
                d[i..].to_owned()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(suffixes(&target), expected_suffixes);
    assert!(target.starts_with("text manual.pdf#page=3 `![code](manual.pdf#page=3)`"));
    assert!(target.contains("\"title ](manual.pdf#page=9\""));
    let op = repo
        .transfer_export(
            owner.into(),
            &blinko_contract::operations::TransferExportRequest {
                format: "zip".into(),
                note_ids: Some(vec![id.into()]),
            },
        )
        .await
        .unwrap();
    run(db.pool(), &registry, "export.notes").await;
    let op = repo.find(owner.into(), op.id).await.unwrap().unwrap();
    let (path, _) = repo.download(&op).await.unwrap();
    let exported = std::fs::read(path).unwrap();
    let parsed = archive::parse(db.pool(), &exported, 100 * 1024 * 1024)
        .await
        .unwrap();
    let rendered = std::str::from_utf8(&parsed.files[&parsed.manifest.notes[0].path]).unwrap();
    assert_eq!(suffixes(rendered), expected_suffixes);
    assert_eq!(
        repo.preflight_format(owner.into(), "zip", &exported)
            .await
            .unwrap()
            .duplicate_count,
        1
    );
    let second = new_owner(db.pool()).await;
    let id = import(db.pool(), &repo, &registry, second, &exported).await;
    let target: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=$1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(suffixes(&target), expected_suffixes);
    assert_eq!(
        repo.preflight_format(second.into(), "zip", &bytes)
            .await
            .unwrap()
            .duplicate_count,
        1
    );
    if remote {
        let paths: Vec<String> =
            sqlx::query_scalar("SELECT path FROM attachments WHERE \"accountId\"=ANY($1)")
                .bind(vec![owner, second])
                .fetch_all(db.pool())
                .await
                .unwrap();
        let live = LiveStorage::new(
            db.pool().clone(),
            repo.root.join("files").to_string_lossy().into_owned(),
            100 * 1024 * 1024,
        )
        .await
        .unwrap();
        let snapshot = live.snapshot().await.unwrap().unwrap();
        for path in paths {
            snapshot
                .delete(&snapshot.key_for_path(&path).unwrap())
                .await
                .unwrap();
        }
        blinko_infra::storage::set_default(db.pool(), None)
            .await
            .unwrap();
    }
    std::fs::remove_dir_all(&repo.root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn changing_only_attachment_suffix_on_an_explicit_source_is_a_conflict() {
    let (db, repo, owner, registry, _) = fixture().await;
    let bytes = external("[chapter](manual.pdf#page=3)", &[("manual.pdf", b"pdf")]);
    import(db.pool(), &repo, &registry, owner, &bytes).await;
    for changed in [
        "[chapter](manual.pdf#page=4)",
        "[chapter](manual.pdf?view=fit#page=3)",
    ] {
        let p = repo
            .preflight_format(
                owner.into(),
                "zip",
                &external(changed, &[("manual.pdf", b"pdf")]),
            )
            .await
            .unwrap();
        assert_eq!(
            p.conflict_count, 1,
            "changed suffix must affect the immutable source digest"
        );
        assert_eq!(p.duplicate_count, 0);
        let op = repo
            .submit_preview(owner.into(), Uuid::parse_str(&p.preview_id).unwrap())
            .await
            .unwrap();
        run(db.pool(), &registry, "import.notes").await;
        let op = repo.find(owner.into(), op.id).await.unwrap().unwrap();
        assert_eq!(op.artifact.unwrap()["conflict_count"], 1);
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(owner)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    std::fs::remove_dir_all(&repo.root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn expanding_archive_links_rejects_oversized_target_before_upload_and_cleans_intents() {
    for remote in [false, true] {
        expansion_limit(remote).await;
    }
}
async fn expansion_limit(remote: bool) {
    let (db, repo, owner, registry, live) = fixture().await;
    if remote {
        enable_minio(db.pool()).await;
    }
    // Stable target URLs are shorter than generated storage paths; retain
    // enough AST destinations to exercise the persisted-body size limit.
    let source = "[x](a)".repeat(40000);
    assert!(source.len() < 1048576);
    let p = repo
        .preflight_format(owner.into(), "zip", &external(&source, &[("a", b"asset")]))
        .await
        .unwrap();
    let op = repo
        .submit_preview(owner.into(), Uuid::parse_str(&p.preview_id).unwrap())
        .await
        .unwrap();
    // Execute the real final-attempt failure path so the durable terminal trigger
    // queues cleanup exactly as it does after exhausted worker retries.
    sqlx::query(
        "UPDATE jobs SET max_attempts=1 WHERE id=(SELECT job_id FROM data_operations WHERE id=$1)",
    )
    .bind(op.id)
    .execute(db.pool())
    .await
    .unwrap();
    let job = claim_next_job_for_kinds(
        &mut db.pool().acquire().await.unwrap(),
        Duration::from_secs(120),
        &["import.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    let result = registry.get("import.notes").unwrap().handle(&job).await;
    assert!(
        result.is_err(),
        "expanded target above 1 MiB must fail, never commit oversized note/provenance/checkpoint"
    );
    assert!(result.unwrap_err().to_string().contains("1 MiB"));
    let current = repo.find(owner.into(), op.id).await.unwrap().unwrap();
    assert_eq!(current.state, "failed");
    assert_eq!(current.processed, 0);
    assert!(current.artifact.is_none());
    for query in [
        "SELECT count(*) FROM notes WHERE \"accountId\"=$1",
        "SELECT count(*) FROM portable_note_sources WHERE owner_id=$1",
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(owner)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
    let items: i64 =
        sqlx::query_scalar("SELECT count(*) FROM data_operation_items WHERE operation_id=$1")
            .bind(op.id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(items, 0);
    let paths: Vec<(String, String)> =
        sqlx::query_as("SELECT path,\"storageState\" FROM attachments WHERE \"accountId\"=$1")
            .bind(owner)
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(paths.len(), 1);
    let storage = live.snapshot().await.unwrap().unwrap();
    for (path, state) in &paths {
        assert_eq!(state, "failed");
        assert!(
            !storage
                .exists(&storage.key_for_path(path).unwrap())
                .await
                .unwrap(),
            "reject before uploading bytes"
        );
    }
    run(db.pool(), &registry, "attachment.object_cleanup").await;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM portable_attachment_intents WHERE operation_id=$1",
    )
    .bind(op.id)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(count, 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments WHERE \"accountId\"=$1")
        .bind(owner)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    // A nearby ordinary link expansion still commits a valid target and bytes.
    let control = new_owner(db.pool()).await;
    let id = import(
        db.pool(),
        &repo,
        &registry,
        control,
        &external(&"[x](a)".repeat(1000), &[("a", b"asset")]),
    )
    .await;
    let target: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=$1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(target.len() < 1048576);
    assert_eq!(markdown::links(&target).unwrap().len(), 1000);
    let path: String = sqlx::query_scalar(
        "SELECT path FROM attachments WHERE \"accountId\"=$1 AND \"storageState\"='ready'",
    )
    .bind(control)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert!(
        storage
            .exists(&storage.key_for_path(&path).unwrap())
            .await
            .unwrap()
    );
    storage
        .delete(&storage.key_for_path(&path).unwrap())
        .await
        .unwrap();
    blinko_infra::storage::set_default(db.pool(), None)
        .await
        .unwrap();
    std::fs::remove_dir_all(&repo.root).unwrap();
}
