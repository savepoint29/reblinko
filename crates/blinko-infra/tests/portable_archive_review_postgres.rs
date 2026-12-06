use blinko_core::{domain::operations::PortableBatch, ports::operations::OperationsRepository};
use blinko_infra::{
    config::AppConfig,
    jobs::{claim_next_job_for_kinds, mark_job_succeeded},
    operations::{Repository, backup::BackupConfig, transfer::normalized},
    postgres::Database,
    worker::JobHandlerRegistry,
};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;
async fn fixture() -> (Database, Repository, i32, JobHandlerRegistry) {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let root = std::env::temp_dir().join(format!("archive-review-{}", Uuid::new_v4()));
    let repo = Repository::new(pool.clone(), &root);
    let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(format!("archive-review-{}", Uuid::new_v4()))
        .fetch_one(pool)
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
    (db, repo, owner, registry)
}
async fn rejected_export(
    db: &Database,
    repo: &Repository,
    registry: &JobHandlerRegistry,
    owner: i32,
    format: &str,
    ids: Vec<i64>,
    reason: &str,
) {
    let op = repo
        .transfer_export(
            owner.into(),
            &blinko_contract::operations::TransferExportRequest {
                format: format.into(),
                note_ids: Some(ids),
            },
        )
        .await
        .unwrap();
    let job = claim_next_job_for_kinds(
        &mut db.pool().acquire().await.unwrap(),
        Duration::from_secs(30),
        &["export.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    let result = registry.get("export.notes").unwrap().handle(&job).await;
    assert!(
        result.is_err(),
        "{reason}: must fail before publishing a self-unreadable or byte-incomplete export"
    );
    let current = repo.find(owner.into(), op.id).await.unwrap().unwrap();
    assert_ne!(current.state, "succeeded");
    assert!(current.artifact.is_none());
    if reason == "resource-bearing raw HTML is unsupported" {
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Markdown links/images")
        );
        assert_eq!(
            current.error_code.as_deref(),
            Some("unsupported_html_resources")
        );
    }
    sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
        .bind(job.id)
        .execute(db.pool())
        .await
        .unwrap();
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn native_zip_manifest_and_markdown_metadata_boundaries_never_publish_unreadable_output() {
    let (db, repo, owner, registry) = fixture().await;
    let mut ids = vec![];
    for _ in 0..20 {
        let id: i32 = sqlx::query_scalar(
            "INSERT INTO notes(content,type,\"accountId\") VALUES($1,1,$2) RETURNING id",
        )
        .bind("x".repeat(900 * 1024))
        .bind(owner)
        .fetch_one(db.pool())
        .await
        .unwrap();
        ids.push(id.into());
    }
    rejected_export(
        &db,
        &repo,
        &registry,
        owner,
        "zip",
        ids,
        "manifest exceeds 16 MiB",
    )
    .await;
    let id:i32=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\",metadata) VALUES('body',1,$1,$2) RETURNING id").bind(owner).bind(json!("x".repeat(65*1024))).fetch_one(db.pool()).await.unwrap();
    for format in ["markdown", "zip"] {
        rejected_export(
            &db,
            &repo,
            &registry,
            owner,
            format,
            vec![id.into()],
            "front matter exceeds 64 KiB",
        )
        .await;
    }
    std::fs::remove_dir_all(&repo.root).ok();
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn zip_html_resource_attributes_fail_explicitly_while_code_and_comments_remain_text() {
    let (db, repo, owner, registry) = fixture().await;
    for body in [
        r#"<img src="/api/file/owned.png">"#,
        r#"<a href='/api/file/owned.bin'>download</a>"#,
        r#"<IMAGE XLINK:href="../assets/owned.svg" />"#,
        r#"<video poster="https://example.test/image.png"></video>"#,
    ] {
        let id: i32 = sqlx::query_scalar(
            "INSERT INTO notes(content,type,\"accountId\") VALUES($1,1,$2) RETURNING id",
        )
        .bind(body)
        .bind(owner)
        .fetch_one(db.pool())
        .await
        .unwrap();
        rejected_export(
            &db,
            &repo,
            &registry,
            owner,
            "zip",
            vec![id.into()],
            "resource-bearing raw HTML is unsupported",
        )
        .await;
    }
    // External ZIP import has the same no-silent-resource-loss boundary.
    {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("a.md", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"<img src='image.png'>").unwrap();
        zip.start_file("image.png", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"bytes").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let result = repo.preflight_format(owner.into(), "zip", &bytes).await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Markdown links/images")
        );
    }
    // Visible Markdown code/examples and harmless HTML must not become resources.
    let body = "`<img src=\"/api/file/code.png\">`\n\n<!--<a href='/api/file/comment.bin'>--><span data-label='href=/api/file/text-only'>harmless</span>";
    let id: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,type,\"accountId\") VALUES($1,1,$2) RETURNING id",
    )
    .bind(body)
    .bind(owner)
    .fetch_one(db.pool())
    .await
    .unwrap();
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
    let job = claim_next_job_for_kinds(
        &mut db.pool().acquire().await.unwrap(),
        Duration::from_secs(30),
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
    mark_job_succeeded(&mut db.pool().acquire().await.unwrap(), job.lease())
        .await
        .unwrap();
    assert_eq!(
        repo.find(owner.into(), op.id).await.unwrap().unwrap().state,
        "succeeded"
    );
    std::fs::remove_dir_all(&repo.root).unwrap();
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn lazy_source_retirement_advances_bounded_batches_and_preserves_active_or_failed_deletes() {
    let (db, repo, owner, _) = fixture().await;
    let pool = db.pool();
    repo.prepare().await.unwrap();
    let batch = PortableBatch {
        notes: vec![
            normalized(
                "retirement".into(),
                "one".into(),
                None,
                None,
                blinko_core::domain::operations::TransferNote {
                    content: "retain".into(),
                    note_type: 1,
                    is_archived: false,
                    is_recycle: false,
                    is_top: false,
                    is_reviewed: false,
                    metadata: None,
                    sort_order: 0,
                },
            )
            .unwrap(),
        ],
        warnings: vec![],
    };
    let input = serde_json::to_value(&batch).unwrap();
    let mut unused = vec![];
    let mut terminal = vec![];
    for _ in 0..101 {
        let id = Uuid::new_v4();
        let name = format!("source-{}.zip", Uuid::new_v4());
        std::fs::write(repo.root.join(&name), b"private unused source").unwrap();
        let mut value = input.clone();
        value["archive"] = json!({"name":name});
        sqlx::query("INSERT INTO portable_transfer_previews(id,owner_id,input,expires_at) VALUES($1,$2,$3,now()-interval '1 hour')").bind(id).bind(owner).bind(value).execute(pool).await.unwrap();
        unused.push((id, name));
        let id = Uuid::new_v4();
        let name = format!("source-{}.zip", Uuid::new_v4());
        std::fs::write(repo.root.join(&name), b"private terminal source").unwrap();
        let mut value = input.clone();
        value["archive"] = json!({"name":name});
        sqlx::query("INSERT INTO data_operations(id,owner_id,kind,state,input,updated_at) VALUES($1,$2,'import.notes','succeeded',$3,now()-interval '1 hour')").bind(id).bind(owner).bind(value).execute(pool).await.unwrap();
        terminal.push((id, name));
    }
    let active = repo.preflight_batch(owner.into(), &batch).await.unwrap();
    let active_id = Uuid::parse_str(&active.preview_id).unwrap();
    let active_name = format!("source-{}.zip", Uuid::new_v4());
    std::fs::write(repo.root.join(&active_name), b"active private source").unwrap();
    sqlx::query("UPDATE portable_transfer_previews SET input=input||$2 WHERE id=$1")
        .bind(active_id)
        .bind(json!({"archive":{"name":active_name}}))
        .execute(pool)
        .await
        .unwrap();
    let operation = repo.submit_preview(owner.into(), active_id).await.unwrap();
    let job = claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        Duration::from_secs(3600),
        &["import.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    sqlx::query("UPDATE data_operations SET state='running' WHERE id=$1")
        .bind(operation.id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE portable_transfer_previews SET expires_at=now()-interval '1 hour' WHERE id=$1",
    )
    .bind(active_id)
    .execute(pool)
    .await
    .unwrap();
    let blocked_id = Uuid::new_v4();
    let blocked_name = format!("source-{}.zip", Uuid::new_v4());
    std::fs::create_dir(repo.root.join(&blocked_name)).unwrap();
    let mut blocked = input.clone();
    blocked["archive"] = json!({"name":blocked_name});
    sqlx::query("INSERT INTO portable_transfer_previews(id,owner_id,input,expires_at,created_at) VALUES($1,$2,$3,now()-interval '1 hour',now()-interval '1 day')").bind(blocked_id).bind(owner).bind(blocked).execute(pool).await.unwrap();
    repo.preflight_batch(owner.into(), &batch).await.unwrap();
    for (id, name) in &unused {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM portable_transfer_previews WHERE id=$1)",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
        if repo.root.join(name).exists() {
            assert!(
                exists,
                "an unprocessed source file must retain its preview reference"
            );
        }
    }
    let active_present: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM portable_transfer_previews WHERE id=$1)")
            .bind(active_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        active_present,
        "an active-lease preview reference survives expiry retirement"
    );
    assert!(repo.root.join(&active_name).exists());
    for _ in 0..5 {
        repo.preflight_batch(owner.into(), &batch).await.unwrap();
    }
    for (id, name) in &unused {
        assert!(!repo.root.join(name).exists());
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM portable_transfer_previews WHERE id=$1)",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!exists);
    }
    for (id, name) in &terminal {
        assert!(
            !repo.root.join(name).exists(),
            "terminal retirement must progress beyond its first 100 records"
        );
        let value: Value = sqlx::query_scalar("SELECT input FROM data_operations WHERE id=$1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
        assert!(
            value.get("archive").is_none(),
            "retired terminal input is durably ineligible for the next batch"
        );
    }
    let blocked_present: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM portable_transfer_previews WHERE id=$1)")
            .bind(blocked_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        blocked_present,
        "failed filesystem retirement retains its reference"
    );
    assert!(repo.root.join(&blocked_name).is_dir());
    assert!(repo.root.join(&active_name).exists());
    sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
        .bind(job.id)
        .execute(pool)
        .await
        .unwrap();
    std::fs::remove_dir_all(&repo.root).unwrap();
}

async fn failed_prefix_retirement(kind: &str) {
    let (db, repo, owner, _) = fixture().await;
    let pool = db.pool();
    repo.prepare().await.unwrap();
    let batch = PortableBatch {
        notes: vec![
            normalized(
                "failed-prefix".into(),
                "one".into(),
                None,
                None,
                blinko_core::domain::operations::TransferNote {
                    content: "retain".into(),
                    note_type: 1,
                    is_archived: false,
                    is_recycle: false,
                    is_top: false,
                    is_reviewed: false,
                    metadata: None,
                    sort_order: 0,
                },
            )
            .unwrap(),
        ],
        warnings: vec![],
    };
    let mut failed = Vec::new();
    for _ in 0..100 {
        let id = Uuid::new_v4();
        let name = format!("source-{}.zip", Uuid::new_v4());
        std::fs::create_dir(repo.root.join(&name)).unwrap();
        let mut input = serde_json::to_value(&batch).unwrap();
        input["archive"] = json!({"name":name});
        if kind == "preview" {
            sqlx::query("INSERT INTO portable_transfer_previews(id,owner_id,input,expires_at) VALUES($1,$2,$3,now()-interval '2 days')").bind(id).bind(owner).bind(input).execute(pool).await.unwrap();
        } else {
            sqlx::query("INSERT INTO data_operations(id,owner_id,kind,state,input,updated_at) VALUES($1,$2,'import.notes','succeeded',$3,now()-interval '2 days')").bind(id).bind(owner).bind(input).execute(pool).await.unwrap();
        }
        failed.push((id, name));
    }
    let mut healthy = vec![];
    for source_kind in ["preview", "operation"] {
        let id = Uuid::new_v4();
        let name = format!("source-{}.zip", Uuid::new_v4());
        std::fs::write(repo.root.join(&name), b"later removable source").unwrap();
        let mut input = serde_json::to_value(&batch).unwrap();
        input["archive"] = json!({"name":name});
        if source_kind == "preview" {
            sqlx::query("INSERT INTO portable_transfer_previews(id,owner_id,input,expires_at) VALUES($1,$2,$3,now()-interval '1 day')").bind(id).bind(owner).bind(input).execute(pool).await.unwrap();
        } else {
            sqlx::query("INSERT INTO data_operations(id,owner_id,kind,state,input,updated_at) VALUES($1,$2,'import.notes','succeeded',$3,now()-interval '1 day')").bind(id).bind(owner).bind(input).execute(pool).await.unwrap();
        }
        healthy.push((source_kind, id, name));
    }
    for _ in 0..4 {
        repo.preflight_batch(owner.into(), &batch).await.unwrap();
    }
    for (source_kind, id, name) in &healthy {
        assert!(
            !repo.root.join(name).exists(),
            "100 permanently failed {kind} deletions must not starve later {source_kind} source retirement"
        );
        if *source_kind == "preview" {
            let retained: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM portable_transfer_previews WHERE id=$1)",
            )
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
            assert!(!retained);
        } else {
            let input: Value = sqlx::query_scalar("SELECT input FROM data_operations WHERE id=$1")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(input["archive_retired"], true);
            assert!(input.get("archive").is_none());
        }
    }
    // Failed references remain durable. Once one underlying failure is repaired,
    // ordinary future preflights must eventually retire that source as well.
    for (id, name) in &failed {
        let query = if kind == "preview" {
            "SELECT input FROM portable_transfer_previews WHERE id=$1"
        } else {
            "SELECT input FROM data_operations WHERE id=$1"
        };
        let input: Value = sqlx::query_scalar(query)
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(input["archive"]["name"], *name);
        assert!(input["archive_retirement_attempted_at"].is_string());
        assert!(repo.root.join(name).is_dir());
    }
    let (_, name) = &failed[0];
    std::fs::remove_dir(repo.root.join(name)).unwrap();
    std::fs::write(repo.root.join(name), b"repaired source").unwrap();
    for _ in 0..4 {
        repo.preflight_batch(owner.into(), &batch).await.unwrap();
    }
    assert!(
        !repo.root.join(name).exists(),
        "durable failed references remain retryable after repair"
    );
    std::fs::remove_dir_all(&repo.root).unwrap();
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn saturated_failed_preview_retirement_does_not_starve_later_previews_or_operations() {
    failed_prefix_retirement("preview").await;
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn saturated_failed_operation_retirement_does_not_starve_later_previews_or_operations() {
    failed_prefix_retirement("operation").await;
}
