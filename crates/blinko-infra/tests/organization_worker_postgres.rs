use blinko_infra::{
    ai::{
        catalog,
        config::{self, ProviderConfig},
    },
    config::AppConfig,
    jobs::{ClaimedJob, claim_next_job_for_kinds},
    organization::{OrganizationJobHandler, Repository},
    postgres::Database,
    worker::JobHandler,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use uuid::Uuid;
async fn fixture(
    output: &str,
) -> (
    Database,
    Repository,
    i32,
    i32,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let output = output.to_owned();
    let server = tokio::spawn(async move {
        loop {
            let (mut conn, _) = listener.accept().await.unwrap();
            let c = counter.clone();
            let out = output.clone();
            tokio::spawn(async move {
                let mut request = vec![0; 32768];
                let n = conn.read(&mut request).await.unwrap();
                assert!(n > 0);
                c.fetch_add(1, Ordering::SeqCst);
                if out == "DENY" {
                    let _=conn.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                }

                let out = if let Some(text) = out.strip_prefix("SLOW:") {
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    text.to_owned()
                } else {
                    out
                };
                let delta =
                    serde_json::json!({"choices":[{"delta":{"content":out},"finish_reason":null}]})
                        .to_string();
                let end = serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
                    .to_string();
                let body = format!("data: {delta}\n\ndata: {end}\n\ndata: [DONE]\n\n");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                conn.write_all(response.as_bytes()).await.unwrap();
            });
        }
    });
    let mut cfg = AppConfig::from_env().unwrap();
    cfg.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&cfg).await.unwrap();
    db.migrate().await.unwrap();
    sqlx::query("UPDATE jobs SET state='succeeded' WHERE kind='organization.generate'")
        .execute(db.pool())
        .await
        .unwrap();
    config::initialize(db.pool()).await.unwrap();
    config::update(
        db.pool(),
        ProviderConfig {
            enabled: true,
            base_url: base,
            model: "fixture".into(),
            timeout_ms: 2000,
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    catalog::initialize(db.pool()).await.unwrap();
    let a: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let n: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('body',$1) RETURNING id",
    )
    .bind(a)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let r = Repository::new(db.pool().clone());
    (db, r, a, n, calls, server)
}
async fn run(db: &Database) {
    let mut registry = blinko_infra::worker::JobHandlerRegistry::new();
    blinko_infra::organization::register(&mut registry, db.pool().clone()).unwrap();
    blinko_infra::worker::worker_tick(
        db.pool(),
        &registry,
        blinko_infra::worker::WorkerConfig::default(),
    )
    .await
    .unwrap();
}
async fn claim(db: &Database) -> ClaimedJob {
    claim_next_job_for_kinds(
        &mut db.pool().acquire().await.unwrap(),
        Duration::from_secs(30),
        &["organization.generate".into()],
    )
    .await
    .unwrap()
    .unwrap()
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn valid_generation_only_proposes_and_does_not_replay() {
    let (db, r, a, n, calls, server) = fixture(r#"{"tags":["rust"],"summary":"short"}"#).await;
    r.generate(a, n, None).await.unwrap();
    let job = claim(&db).await;
    let h = OrganizationJobHandler::new(db.pool().clone());
    h.handle(&job).await.unwrap();
    h.handle(&job).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let v = r.get(a, n).await.unwrap();
    assert_eq!(v.suggestion.unwrap().state, "ready");
    assert!(v.summary.is_none());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=$1")
            .bind(n)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "body"
    );
    server.abort();
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn malformed_output_and_budget_fail_without_mutation() {
    let (db, r, a, n, calls, server) = fixture("not JSON").await;
    r.generate(a, n, None).await.unwrap();
    run(&db).await;
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "failed"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    sqlx::query("UPDATE notes SET content=repeat('x',1000000) WHERE id=$1")
        .bind(n)
        .execute(db.pool())
        .await
        .unwrap();
    r.generate(a, n, None).await.unwrap();
    run(&db).await;
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "failed"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn recovered_dispatch_is_unknown_without_resend_and_lease_is_fenced() {
    let (db, r, a, n, calls, server) = fixture(r#"{"tags":[],"summary":"ok"}"#).await;
    let s = r.generate(a, n, None).await.unwrap().suggestion.unwrap();
    let job = claim(&db).await;
    sqlx::query(
        "UPDATE ai_organization SET state='generating',dispatched_at=clock_timestamp() WHERE id=$1",
    )
    .bind(s.id)
    .execute(db.pool())
    .await
    .unwrap();
    OrganizationJobHandler::new(db.pool().clone())
        .handle(&job)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "unknown"
    );
    r.generate(a, n, None).await.unwrap();
    let job = claim(&db).await;
    sqlx::query(
        "UPDATE jobs SET lease_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(job.id)
    .execute(db.pool())
    .await
    .unwrap();
    OrganizationJobHandler::new(db.pool().clone())
        .handle(&job)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn stale_provider_completion_and_hourly_quota_are_fenced() {
    let (db, r, a, n, calls, server) =
        fixture("SLOW:{\"tags\":[],\"summary\":\"old summary\"}").await;
    r.generate(a, n, None).await.unwrap();
    let job = claim(&db).await;
    let h = OrganizationJobHandler::new(db.pool().clone());
    let task = tokio::spawn(async move { h.handle(&job).await });
    for _ in 0..100 {
        if calls.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    sqlx::query("UPDATE notes SET content='newer' WHERE id=$1")
        .bind(n)
        .execute(db.pool())
        .await
        .unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "stale"
    );
    sqlx::query("UPDATE jobs SET state='succeeded' WHERE kind='organization.generate'")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO ai_organization(owner_id,note_id,origin,settings_version,input_revision,input_hash,options,state,dispatched_at) SELECT $1,$2,'manual',1,1,'fixture','{}'::jsonb,'unknown',clock_timestamp() FROM generate_series(1,60)").bind(a).bind(n).execute(db.pool()).await.unwrap();
    r.generate(a, n, None).await.unwrap();
    run(&db).await;
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "skipped"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn concurrent_owner_dispatch_and_twenty_target_admission_are_bounded() {
    let (db, r, a, n, calls, server) = fixture("SLOW:{\"tags\":[],\"summary\":\"slow\"}").await;
    r.generate(a, n, None).await.unwrap();
    let job = claim(&db).await;
    let h = OrganizationJobHandler::new(db.pool().clone());
    let task = tokio::spawn(async move { h.handle(&job).await });
    for _ in 0..100 {
        if calls.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let n2: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('other note',$1) RETURNING id",
    )
    .bind(a)
    .fetch_one(db.pool())
    .await
    .unwrap();
    r.generate(a, n2, None).await.unwrap();
    let job = claim(&db).await;
    OrganizationJobHandler::new(db.pool().clone())
        .handle(&job)
        .await
        .unwrap();
    assert_eq!(
        r.get(a, n2).await.unwrap().suggestion.unwrap().state,
        "skipped"
    );
    task.await.unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    for _ in 0..21 {
        let n: i32 = sqlx::query_scalar(
            "INSERT INTO notes(content,\"accountId\") VALUES('queued',$1) RETURNING id",
        )
        .bind(a)
        .fetch_one(db.pool())
        .await
        .unwrap();
        r.generate(a, n, None).await.unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM ai_organization WHERE owner_id=$1 AND state='queued'"
        )
        .bind(a)
        .fetch_one(db.pool())
        .await
        .unwrap(),
        20
    );
    server.abort();
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn rejected_credentials_are_terminal_and_changed_model_cannot_apply() {
    let (db, r, a, n, calls, server) = fixture("DENY").await;
    r.generate(a, n, None).await.unwrap();
    run(&db).await;
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "failed"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
    let (db, r, a, n, _, server) = fixture(r#"{"tags":[],"summary":"summary"}"#).await;
    r.generate(a, n, None).await.unwrap();
    run(&db).await;
    let s = r.get(a, n).await.unwrap().suggestion.unwrap();
    assert_eq!(s.state, "ready");
    let mut c = catalog::load(db.pool()).await.unwrap().definition;
    c.enabled = false;
    catalog::save(db.pool(), c.revision, c, Default::default())
        .await
        .unwrap();
    assert!(
        r.apply(
            a,
            n,
            s.id,
            blinko_infra::organization::ApplyRequest {
                version: s.version,
                tags: vec![],
                summary: true
            }
        )
        .await
        .is_err()
    );
    server.abort();
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn review_note_deletion_cannot_refund_hourly_dispatch_quota() {
    let (db, r, a, n, calls, server) =
        fixture(r#"{"tags":[],"summary":"must not dispatch"}"#).await;
    sqlx::query("INSERT INTO ai_organization(owner_id,note_id,origin,settings_version,input_revision,input_hash,options,state,dispatched_at) SELECT $1,$2,'manual',1,1,'fixture','{}'::jsonb,'unknown',clock_timestamp() FROM generate_series(1,60)").bind(a).bind(n).execute(db.pool()).await.unwrap();
    sqlx::query("DELETE FROM notes WHERE id=$1")
        .bind(n)
        .execute(db.pool())
        .await
        .unwrap();
    let n: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('another note',$1) RETURNING id",
    )
    .bind(a)
    .fetch_one(db.pool())
    .await
    .unwrap();
    r.generate(a, n, None).await.unwrap();
    run(&db).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "deleting notes cannot erase already consumed provider quota"
    );
    assert_eq!(
        r.get(a, n).await.unwrap().suggestion.unwrap().state,
        "skipped"
    );

    sqlx::query("UPDATE ai_organization_dispatches SET dispatched_at=clock_timestamp()-interval '2 hours' WHERE owner_id=$1").bind(a).execute(db.pool()).await.unwrap();
    r.generate(a, n, None).await.unwrap();
    run(&db).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the rolling window must recover after expiry"
    );
    server.abort();
}
