use blinko_core::{
    ActorContext, application::operations::OperationsService, domain::operations::ExportSelection,
};
use blinko_infra::{
    config::AppConfig,
    jobs::{claim_next_job_for_kinds, mark_job_succeeded},
    operations::{Repository, backup::BackupConfig},
    postgres::Database,
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;
async fn run(pool: &sqlx::PgPool, registry: &Arc<JobHandlerRegistry>) {
    assert!(matches!(
        worker_tick(pool, registry, WorkerConfig::default())
            .await
            .unwrap(),
        WorkerTick::Succeeded(_)
    ));
}
async fn report(
    service: &OperationsService,
    actor: &ActorContext,
    id: Uuid,
    new: i64,
    duplicate: i64,
    conflict: i64,
) {
    let op = service.find(actor, id).await.unwrap();
    assert_eq!(op.state, "succeeded");
    let value = op.artifact.unwrap();
    assert_eq!(value["new_count"], new);
    assert_eq!(value["duplicate_count"], duplicate);
    assert_eq!(value["conflict_count"], conflict);
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn portable_json_timestamps_identity_and_reimports() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("transfer-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let actor = ActorContext {
        account_id: owner.into(),
        role: "user".into(),
    };
    let root = std::env::temp_dir().join(format!("transfer-{}", Uuid::new_v4()));
    let repo = Repository::new(pool.clone(), &root);
    let service = OperationsService::new(Arc::new(repo.clone()));
    let native:i32=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\",\"createdAt\",\"updatedAt\") VALUES('same #tag',1,$1,'2020-01-02T03:04:05.123+08:00','2021-02-03T04:05:06.789123-03:00') RETURNING id").bind(owner).fetch_one(pool).await.unwrap();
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
    let op = service
        .export_selection(
            &actor,
            &ExportSelection {
                format: "json".into(),
                note_ids: Some(vec![native.into()]),
            },
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    let op = service.find(&actor, op.id).await.unwrap();
    assert_eq!(op.state, "succeeded");
    let (path, _) = repo.download(&op).await.unwrap();
    let bytes = std::fs::read(path).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["format"], "blinko-notes-v2");
    assert_eq!(
        value["notes"][0]["created_at"],
        "2020-01-01T19:04:05.123000Z"
    );
    assert_eq!(
        value["notes"][0]["updated_at"],
        "2021-02-03T07:05:06.789123Z"
    );
    // A native export is already mapped: importing it back cannot duplicate itself.
    let preview = repo.preflight_json(actor.account_id, &bytes).await.unwrap();
    assert_eq!(preview.duplicate_count, 1);
    let imported = repo
        .submit_preview(
            actor.account_id,
            Uuid::parse_str(&preview.preview_id).unwrap(),
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    report(&service, &actor, imported.id, 0, 1, 0).await;
    let legacy = service.export(&actor).await.unwrap();
    run(pool, &registry).await;
    let (path, _) = repo
        .download(&service.find(&actor, legacy.id).await.unwrap())
        .await
        .unwrap();
    let legacy: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(legacy["format"], "blinko-notes-v1");
    assert!(legacy["notes"][0].get("created_at").is_none());
    let mut input = json!({"format":"blinko-notes-v2","version":2,"source_namespace":"foreign-instance","notes":[{"source_id":"one","content":"identical #two/tags","type":1,"created_at":"2010-01-02T03:04:05.123+08:00","updated_at":"2011-01-02T03:04:05.999999Z"},{"source_id":"two","source_namespace":"another-instance","content":"identical #two/tags","type":1,"created_at":"2010-01-02T03:04:05.123+08:00","updated_at":"2011-01-02T03:04:05.999999Z"}]});
    let raw = serde_json::to_vec(&input).unwrap();
    let preview = repo.preflight_json(actor.account_id, &raw).await.unwrap();
    assert_eq!(preview.new_count, 2);
    // Concurrent submission of one preview produces exactly one operation/job.
    let id = Uuid::parse_str(&preview.preview_id).unwrap();
    let (a, b) = tokio::join!(
        repo.submit_preview(actor.account_id, id),
        repo.submit_preview(actor.account_id, id)
    );
    let a = a.unwrap();
    assert_eq!(a.id, b.unwrap().id);
    // Independent operations on the same input run concurrently and create one
    // target per source; two equal-content, distinct source IDs both survive.
    let second = repo.preflight_json(actor.account_id, &raw).await.unwrap();
    let second = repo
        .submit_preview(
            actor.account_id,
            Uuid::parse_str(&second.preview_id).unwrap(),
        )
        .await
        .unwrap();
    let config = WorkerConfig {
        lease_duration: Duration::from_secs(30),
        ..WorkerConfig::default()
    };
    let mut connection = pool.acquire().await.unwrap();
    let j1 = claim_next_job_for_kinds(
        &mut connection,
        config.lease_duration,
        &["import.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    let j2 = claim_next_job_for_kinds(
        &mut connection,
        config.lease_duration,
        &["import.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    drop(connection);
    let handler = registry.get("import.notes").unwrap();
    let (a_result, b_result) = tokio::join!(handler.handle(&j1), handler.handle(&j2));
    a_result.unwrap();
    b_result.unwrap();
    for job in [&j1, &j2] {
        mark_job_succeeded(&mut pool.acquire().await.unwrap(), job.lease())
            .await
            .unwrap();
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notes WHERE \"accountId\"=$1 AND content='identical #two/tags'",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(count, 2);
    let results: Vec<Value> =
        sqlx::query_scalar("SELECT artifact FROM data_operations WHERE id=ANY($1)")
            .bind(vec![a.id, second.id])
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        results
            .iter()
            .map(|v| v["new_count"].as_i64().unwrap())
            .sum::<i64>(),
        2
    );
    assert_eq!(
        results
            .iter()
            .map(|v| v["duplicate_count"].as_i64().unwrap())
            .sum::<i64>(),
        2
    );
    let times:(String,String)=sqlx::query_as("SELECT \"createdAt\"::text,\"updatedAt\"::text FROM notes WHERE \"accountId\"=$1 AND content='identical #two/tags' ORDER BY id LIMIT 1").bind(owner).fetch_one(pool).await.unwrap();
    assert!(times.0.contains("2010-01-01 19:04:05.123"));
    assert!(times.1.contains("999999"));
    let ids: Vec<i32> = sqlx::query_scalar(
        "SELECT id FROM notes WHERE \"accountId\"=$1 AND content='identical #two/tags' ORDER BY id",
    )
    .bind(owner)
    .fetch_all(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE notes SET content='user edited' WHERE id=$1")
        .bind(ids[0])
        .execute(pool)
        .await
        .unwrap();
    blinko_core::ports::notes::NoteRepository::delete_owned(
        &blinko_infra::notes::PostgresNoteRepository::new(pool.clone()),
        actor.account_id,
        ids[1].into(),
    )
    .await
    .unwrap();
    let preview = repo.preflight_json(actor.account_id, &raw).await.unwrap();
    assert_eq!(preview.duplicate_count, 2);
    let op = repo
        .submit_preview(
            actor.account_id,
            Uuid::parse_str(&preview.preview_id).unwrap(),
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    report(&service, &actor, op.id, 0, 2, 0).await;
    input["notes"][0]["content"] = json!("source changed");
    input["notes"][1]["updated_at"] = json!("2025-01-01T00:00:00Z");
    let preview = repo
        .preflight_json(actor.account_id, &serde_json::to_vec(&input).unwrap())
        .await
        .unwrap();
    assert_eq!(preview.conflict_count, 2);
    let op = repo
        .submit_preview(
            actor.account_id,
            Uuid::parse_str(&preview.preview_id).unwrap(),
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    report(&service, &actor, op.id, 0, 0, 2).await;
    let content: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=$1")
        .bind(ids[0])
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(content, "user edited");
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes WHERE id=$1)")
        .bind(ids[1])
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!exists);
    // Mixed-origin re-export preserves identities, including after target edits.
    let op = service
        .export_selection(
            &actor,
            &ExportSelection {
                format: "json".into(),
                note_ids: None,
            },
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    let (path, _) = repo
        .download(&service.find(&actor, op.id).await.unwrap())
        .await
        .unwrap();
    let mixed: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(
        mixed["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["source_namespace"] == "foreign-instance" && n["source_id"] == "one")
    );
    let preview = repo
        .preflight_json(actor.account_id, &serde_json::to_vec(&mixed).unwrap())
        .await
        .unwrap();
    assert_eq!(preview.new_count, 0);
    assert_eq!(preview.conflict_count, 1);
    let v1 =
        json!({"format":"blinko-notes-v1","notes":[{"content":"legacy missing dates","type":-1}]});
    let v1 = serde_json::to_vec(&v1).unwrap();
    for new in [1, 0] {
        let preview = repo.preflight_json(actor.account_id, &v1).await.unwrap();
        assert!(preview.warnings.iter().any(|w| w.contains("v1")));
        let op = repo
            .submit_preview(
                actor.account_id,
                Uuid::parse_str(&preview.preview_id).unwrap(),
            )
            .await
            .unwrap();
        run(pool, &registry).await;
        report(&service, &actor, op.id, new, 1 - new, 0).await;
    }
    // Re-exporting a date-less legacy import now carries its actual target
    // timestamps, but remains the same unchanged source on round trip.
    let legacy_id: i64 = sqlx::query_scalar(
        "SELECT id::bigint FROM notes WHERE \"accountId\"=$1 AND content='legacy missing dates'",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let exported = service
        .export_selection(
            &actor,
            &ExportSelection {
                format: "json".into(),
                note_ids: Some(vec![legacy_id]),
            },
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    let (path, _) = repo
        .download(&service.find(&actor, exported.id).await.unwrap())
        .await
        .unwrap();
    let preview = repo
        .preflight_json(actor.account_id, &std::fs::read(path).unwrap())
        .await
        .unwrap();
    assert_eq!(
        preview.duplicate_count, 1,
        "unchanged legacy-origin v2 export is still a duplicate"
    );
    // Owner isolation, expiry and stale lease never alter provenance/checkpoints.
    let preview = repo.preflight_json(actor.account_id, &raw).await.unwrap();
    let id = Uuid::parse_str(&preview.preview_id).unwrap();
    assert!(repo.submit_preview(0, id).await.is_err());
    sqlx::query(
        "UPDATE portable_transfer_previews SET expires_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    assert!(repo.submit_preview(actor.account_id, id).await.is_err());
    input["notes"][0]["source_id"] = json!("expired-lease");
    input["notes"].as_array_mut().unwrap().truncate(1);
    let preview = repo
        .preflight_json(actor.account_id, &serde_json::to_vec(&input).unwrap())
        .await
        .unwrap();
    let op = repo
        .submit_preview(
            actor.account_id,
            Uuid::parse_str(&preview.preview_id).unwrap(),
        )
        .await
        .unwrap();
    let job = claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        config.lease_duration,
        &["import.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    sqlx::query("UPDATE jobs SET lease_expires_at=now()-interval '1 second' WHERE id=$1")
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
    let items: i64 =
        sqlx::query_scalar("SELECT count(*) FROM data_operation_items WHERE operation_id=$1")
            .bind(op.id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(items, 0);
    let sources: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM portable_note_sources WHERE source_id='expired-lease'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(sources, 0);
    service.cancel(&actor, op.id).await.unwrap();
    sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
        .bind(job.id)
        .execute(pool)
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn lease_expiring_during_item_commit_rolls_back_note_source_tags_and_checkpoint() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("lease-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let root = std::env::temp_dir().join(format!("lease-transfer-{}", Uuid::new_v4()));
    let repo = Repository::new(pool.clone(), &root);
    let bytes = serde_json::to_vec(
        &json!({"format":"blinko-notes-v1","notes":[{"content":"delayed item #atomic","type":0}]}),
    )
    .unwrap();
    let preview = repo.preflight_json(owner.into(), &bytes).await.unwrap();
    let op = repo
        .submit_preview(owner.into(), Uuid::parse_str(&preview.preview_id).unwrap())
        .await
        .unwrap();
    sqlx::query("CREATE FUNCTION transfer_delay_item() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(0.2); RETURN NEW; END $$").execute(pool).await.unwrap();
    sqlx::query("CREATE TRIGGER transfer_delay_item BEFORE INSERT ON data_operation_items FOR EACH ROW EXECUTE FUNCTION transfer_delay_item()").execute(pool).await.unwrap();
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
    let job = claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        Duration::from_millis(100),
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
    let sources: i64 =
        sqlx::query_scalar("SELECT count(*) FROM portable_note_sources WHERE owner_id=$1")
            .bind(owner)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        sources, 0,
        "an expired item transaction must roll back its source mapping"
    );
    let notes: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"accountId\"=$1")
        .bind(owner)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(notes, 0);
    let items: i64 =
        sqlx::query_scalar("SELECT count(*) FROM data_operation_items WHERE operation_id=$1")
            .bind(op.id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(items, 0);
    sqlx::query("DROP TRIGGER transfer_delay_item ON data_operation_items")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DROP FUNCTION transfer_delay_item()")
        .execute(pool)
        .await
        .unwrap();
    // A fresh generation can complete the same input after the expired attempt.
    let job = claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        Duration::from_secs(10),
        &["import.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    registry
        .get("import.notes")
        .unwrap()
        .handle(&job)
        .await
        .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM portable_note_sources WHERE owner_id=$1")
            .bind(owner)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    mark_job_succeeded(&mut pool.acquire().await.unwrap(), job.lease())
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn portable_utc_boundaries_reject_offset_crossings_and_roundtrip_extremes() {
    use blinko_infra::operations::transfer::{normalize_timestamp, parse_json};
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    for timestamp in [
        "9999-12-31T23:00:00.999999-02:00",
        "0001-01-01T00:00:00.000001+02:00",
    ] {
        assert!(
            normalize_timestamp(pool, Some(json!(timestamp)))
                .await
                .is_err(),
            "UTC offset crossing must reject {timestamp}"
        );
    }
    let notes = [
        (
            "minimum",
            "0001-01-01T02:00:00.000001+02:00",
            "0001-01-01T00:00:00.000001Z",
        ),
        (
            "maximum",
            "9999-12-31T21:59:59.999999-02:00",
            "9999-12-31T23:59:59.999999Z",
        ),
    ];
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("utc-boundary-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let actor = ActorContext {
        account_id: owner.into(),
        role: "user".into(),
    };
    let root = std::env::temp_dir().join(format!("utc-transfer-{}", Uuid::new_v4()));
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
    let input = json!({"format":"blinko-notes-v2","version":2,"source_namespace":"utc-boundary","notes":notes.iter().map(|(id,date,_)|json!({"source_id":id,"content":id,"type":0,"created_at":date,"updated_at":date})).collect::<Vec<_>>()});
    let preview = repo
        .preflight_json(actor.account_id, &serde_json::to_vec(&input).unwrap())
        .await
        .unwrap();
    repo.submit_preview(
        actor.account_id,
        Uuid::parse_str(&preview.preview_id).unwrap(),
    )
    .await
    .unwrap();
    run(pool, &registry).await;
    let op = service
        .export_selection(
            &actor,
            &ExportSelection {
                format: "json".into(),
                note_ids: None,
            },
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    let (path, _) = repo
        .download(&service.find(&actor, op.id).await.unwrap())
        .await
        .unwrap();
    let bytes = std::fs::read(path).unwrap();
    let normalized = parse_json(pool, &bytes).await.unwrap();
    for (_, _, expected) in notes {
        assert!(
            normalized
                .notes
                .iter()
                .any(|n| n.created_at.as_deref() == Some(expected)
                    && n.updated_at.as_deref() == Some(expected))
        );
    }
    let preview = repo.preflight_json(actor.account_id, &bytes).await.unwrap();
    assert_eq!(preview.duplicate_count, 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn oversized_export_is_rejected_before_row_fetch_or_provenance_commit() {
    use blinko_core::AppError;
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("export-bounds-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let actor = ActorContext {
        account_id: owner.into(),
        role: "user".into(),
    };
    let root = std::env::temp_dir().join(format!("bounded-export-{}", Uuid::new_v4()));
    let guarded_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO public,pg_catalog")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&std::env::var("TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let repo = Repository::new(guarded_pool.clone(), &root);
    let service = OperationsService::new(Arc::new(repo.clone()));
    sqlx::query("INSERT INTO notes(content,type,\"accountId\") SELECT repeat('X',1048576),0,$1 FROM generate_series(1,9)").bind(owner).execute(pool).await.unwrap();
    let small:i64=sqlx::query_scalar("INSERT INTO notes(content,type,\"accountId\") VALUES('small selected note',0,$1) RETURNING id::bigint").bind(owner).fetch_one(pool).await.unwrap();
    let mut registry = JobHandlerRegistry::new();
    blinko_infra::operations::register(
        &mut registry,
        guarded_pool.clone(),
        root.clone(),
        BackupConfig {
            database_url: std::env::var("TEST_DATABASE_URL").unwrap(),
            storage_root: root.join("files"),
        },
    )
    .unwrap();
    let registry = Arc::new(registry);
    // An exact overload makes fetching full export rows fail distinctly. The
    // aggregate guard uses only count/octet_length and must never call this.
    sqlx::raw_sql("CREATE FUNCTION public.jsonb_build_object(text,varchar,text,int,text,bool,text,bool,text,bool,text,bool,text,json,text,int,text,text,text,text,text,text,text,text) RETURNS jsonb LANGUAGE plpgsql AS $$ BEGIN IF octet_length($2)>=1048576 THEN RAISE EXCEPTION 'oversized export row materialized'; END IF; RETURN pg_catalog.jsonb_build_object($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24); END $$").execute(pool).await.unwrap();
    let fetch_guard=sqlx::query("SELECT jsonb_build_object('content',repeat('X',1048576)::varchar,'type',0,'is_archived',false,'is_recycle',false,'is_top',false,'is_reviewed',false,'metadata',NULL::json,'sort_order',0,'source_id','1'::text,'source_namespace','fixture'::text,'created_at','date'::text,'updated_at','date'::text)").execute(&guarded_pool).await.unwrap_err();
    assert!(
        fetch_guard
            .to_string()
            .contains("oversized export row materialized")
    );
    for legacy in [false, true] {
        let op = if legacy {
            service.export(&actor).await.unwrap()
        } else {
            service
                .export_selection(
                    &actor,
                    &ExportSelection {
                        format: "json".into(),
                        note_ids: None,
                    },
                )
                .await
                .unwrap()
        };
        let job = claim_next_job_for_kinds(
            &mut pool.acquire().await.unwrap(),
            Duration::from_secs(10),
            &["export.notes".into()],
        )
        .await
        .unwrap()
        .unwrap();
        let error = registry
            .get("export.notes")
            .unwrap()
            .handle(&job)
            .await
            .unwrap_err();
        assert!(
            matches!(error,AppError::InvalidInput(ref message) if message.contains("8 MiB")),
            "oversized input must reject before materialization: {error:?}"
        );
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM portable_note_sources WHERE owner_id=$1")
                .bind(owner)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
        assert!(
            service
                .find(&actor, op.id)
                .await
                .unwrap()
                .artifact
                .is_none()
        );
        sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
            .bind(job.id)
            .execute(pool)
            .await
            .unwrap();
    }
    // A small explicit selection must ignore other oversized owned notes.
    let op = service
        .export_selection(
            &actor,
            &ExportSelection {
                format: "json".into(),
                note_ids: Some(vec![small]),
            },
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    assert_eq!(service.find(&actor, op.id).await.unwrap().total, 1);
    sqlx::query("DROP FUNCTION public.jsonb_build_object(text,varchar,text,int,text,bool,text,bool,text,bool,text,bool,text,json,text,int,text,text,text,text,text,text,text,text)").execute(pool).await.unwrap();
    // An all-note export from another owner ignores this owner's large dataset.
    let foreign_owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("export-foreign-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query("INSERT INTO notes(content,type,\"accountId\") VALUES('foreign small note',0,$1)")
        .bind(foreign_owner)
        .execute(pool)
        .await
        .unwrap();
    let foreign_actor = ActorContext {
        account_id: foreign_owner.into(),
        role: "user".into(),
    };
    let op = service
        .export_selection(
            &foreign_actor,
            &ExportSelection {
                format: "json".into(),
                note_ids: None,
            },
        )
        .await
        .unwrap();
    run(pool, &registry).await;
    assert_eq!(service.find(&foreign_actor, op.id).await.unwrap().total, 1);
    // Raw text below 8 MiB can exceed the exact JSON limit through escaping.
    let escape_owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("export-escape-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query("INSERT INTO notes(content,type,\"accountId\") SELECT repeat(chr(34),1048576),0,$1 FROM generate_series(1,5)").bind(escape_owner).execute(pool).await.unwrap();
    let escape_actor = ActorContext {
        account_id: escape_owner.into(),
        role: "user".into(),
    };
    service
        .export_selection(
            &escape_actor,
            &ExportSelection {
                format: "json".into(),
                note_ids: None,
            },
        )
        .await
        .unwrap();
    let job = claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        Duration::from_secs(10),
        &["export.notes".into()],
    )
    .await
    .unwrap()
    .unwrap();
    let error = registry
        .get("export.notes")
        .unwrap()
        .handle(&job)
        .await
        .unwrap_err();
    assert!(
        matches!(error,AppError::InvalidInput(ref message) if message.contains("8 MiB")),
        "escaped JSON must hit the exact serialized bound: {error:?}"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM portable_note_sources WHERE owner_id=$1")
            .bind(escape_owner)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        count, 0,
        "exact serialized-size rejection must precede provenance commit"
    );
    sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
        .bind(job.id)
        .execute(pool)
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn stable_json_dependencies_are_scoped_to_the_exporting_catalog() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let namespace: uuid::Uuid =
        sqlx::query_scalar("SELECT namespace FROM portable_transfer_namespace WHERE id=1")
            .fetch_one(database.pool())
            .await
            .unwrap();
    let mut input = json!({"format":"blinko-notes-v2","version":2,"source_namespace":"source" ,"notes":[{"source_id":"one","created_at":"2020-01-01T00:00:00Z","updated_at":"2020-01-01T00:00:00Z","content":"[file](/api/v2/resources/1/content)","type":0}]});
    assert!(
        blinko_infra::operations::transfer::parse_json(
            database.pool(),
            &serde_json::to_vec(&input).unwrap()
        )
        .await
        .is_err(),
        "foreign numeric attachment identity must not bind a local object"
    );
    input["attachment_namespace"] = json!(namespace.to_string());
    assert!(
        blinko_infra::operations::transfer::parse_json(
            database.pool(),
            &serde_json::to_vec(&input).unwrap()
        )
        .await
        .is_ok()
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn full_json_export_roundtrips_stable_attachment_namespace() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("stable-export-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let actor = ActorContext {
        account_id: owner.into(),
        role: "user".into(),
    };
    sqlx::query("INSERT INTO notes(content,type,\"accountId\") VALUES('[file](/api/v2/resources/1/content)',0,$1)").bind(owner).execute(pool).await.unwrap();
    let root = std::env::temp_dir().join(format!("stable-export-{}", Uuid::new_v4()));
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
    let operation = service.export(&actor).await.unwrap();
    run(pool, &Arc::new(registry)).await;
    let operation = service.find(&actor, operation.id).await.unwrap();
    let (path, _) = repo.download(&operation).await.unwrap();
    let bytes = std::fs::read(path).unwrap();
    blinko_infra::operations::transfer::parse_json(pool, &bytes)
        .await
        .expect("full export must remain importable into its own attachment catalog");
    let output: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(output["format"], "blinko-notes-v2");
    assert!(output["attachment_namespace"].is_string());
    std::fs::remove_dir_all(root).unwrap();
}
