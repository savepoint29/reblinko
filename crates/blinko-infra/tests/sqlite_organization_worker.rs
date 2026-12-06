use blinko_core::domain::note::NewNote;
use blinko_infra::{
    sqlite::{database::SqliteDatabase, organization::Repository},
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick_with},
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

async fn fixture(
    output: &str,
) -> (
    SqliteDatabase,
    Repository,
    i32,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let output = output.to_owned();
    let server = tokio::spawn(async move {
        loop {
            let (mut conn, _) = listener.accept().await.unwrap();
            let count = count.clone();
            let output = output.clone();
            tokio::spawn(async move {
                let mut request = vec![0; 32768];
                let read = conn.read(&mut request).await.unwrap();
                assert!(read > 0);
                count.fetch_add(1, Ordering::SeqCst);
                if output == "DENY" {
                    let _=conn.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                }
                let text = if let Some(text) = output.strip_prefix("SLOW:") {
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    text
                } else {
                    &output
                };
                let delta = serde_json::json!({"choices":[{"delta":{"content":text},"finish_reason":null}]});
                let end = serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]});
                let body = format!("data: {delta}\n\ndata: {end}\n\ndata: [DONE]\n\n");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.write_all(response.as_bytes()).await;
            });
        }
    });
    let db = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    sqlx::query("INSERT INTO accounts(id,name,password) VALUES(1,'owner','hash')")
        .execute(db.pool())
        .await
        .unwrap();
    let legacy = serde_json::json!({"enabled":true,"protocol":"openai-compatible","base_url":base,"model":"fixture","api_key":"test-secret","timeout_ms":3000});
    sqlx::query("INSERT INTO config(key,config) VALUES('p6.ai.provider.v1',?)")
        .bind(legacy.to_string())
        .execute(db.pool())
        .await
        .unwrap();
    blinko_infra::sqlite::catalog::initialize(db.pool())
        .await
        .unwrap();
    let ports = db.repositories().await.unwrap();
    let n = ports
        .notes
        .create_with_relations(
            1,
            &NewNote {
                content: "body".into(),
                ..Default::default()
            },
            &Default::default(),
        )
        .await
        .unwrap();
    let org = Repository::new(db.pool().clone());
    org.generate(1, n.id as i32, None).await.unwrap();
    (db, org, n.id as i32, calls, server)
}
async fn run(db: &SqliteDatabase) -> WorkerTick {
    let ports = db.repositories().await.unwrap();
    let mut handlers = JobHandlerRegistry::new();
    blinko_infra::sqlite::organization::register(&mut handlers, db.pool().clone()).unwrap();
    worker_tick_with(
        ports.queue.as_ref(),
        ports.barrier.as_ref(),
        &handlers,
        WorkerConfig::default(),
    )
    .await
    .unwrap()
}
#[tokio::test]
async fn real_provider_worker_publishes_once_without_applying_content() {
    let (db, org, n, calls, server) = fixture(r#"{"tags":["rust"],"summary":"Summary."}"#).await;
    assert!(matches!(run(&db).await, WorkerTick::Succeeded(_)));
    assert_eq!(
        org.get(1, n).await.unwrap().suggestion.unwrap().state,
        "ready"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(run(&db).await, WorkerTick::Idle);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=?")
            .bind(n)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "body"
    );
    server.abort();
}
#[tokio::test]
async fn invalid_output_and_rejected_provider_fail_without_retrying() {
    for output in ["not-json", "DENY"] {
        let (db, org, n, calls, server) = fixture(output).await;
        assert!(matches!(run(&db).await, WorkerTick::Succeeded(_)));
        let s = org.get(1, n).await.unwrap().suggestion.unwrap();
        assert_eq!(s.state, "failed");
        assert!(!s.error.unwrap().contains("test-secret"));
        assert_eq!(run(&db).await, WorkerTick::Idle);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
#[tokio::test]
async fn editing_during_generation_fences_result() {
    let (db, org, n, calls, server) =
        fixture("SLOW:{\"tags\":[\"rust\"],\"summary\":\"Summary.\"}").await;
    let work = tokio::spawn({
        let db = db.clone();
        async move { run(&db).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let ports = db.repositories().await.unwrap();
    ports
        .notes
        .update_with_relations(
            1,
            n as i64,
            &blinko_core::domain::note::NotePatch {
                content: Some("edited".into()),
                ..Default::default()
            },
            &Default::default(),
        )
        .await
        .unwrap();
    work.await.unwrap();
    let s = org.get(1, n).await.unwrap().suggestion.unwrap();
    assert_eq!(s.state, "stale");
    assert!(s.result.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn dispatched_job_recovery_never_resends_and_old_lease_cannot_publish() {
    let (db, org, n, calls, server) = fixture(r#"{"tags":[],"summary":"Summary."}"#).await;
    let p = db.repositories().await.unwrap();
    let job = p
        .queue
        .claim_next(&["organization.generate".into()], Duration::from_secs(30))
        .await
        .unwrap()
        .unwrap();
    let dispatch = org.claim(&job).await.unwrap().unwrap();
    sqlx::query("UPDATE jobs SET lease_expires_at=0 WHERE id=?")
        .bind(job.id)
        .execute(db.pool())
        .await
        .unwrap();
    org.publish(
        &job,
        dispatch.id,
        Some(r#"{"tags":[],"summary":"Old lease."}"#),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(run(&db).await, WorkerTick::Succeeded(_)));
    let s = org.get(1, n).await.unwrap().suggestion.unwrap();
    assert_eq!(s.state, "unknown");
    assert!(s.result.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.abort();
}
#[tokio::test]
async fn context_overflow_is_rejected_before_dispatch_or_provider_io() {
    let (db, org, _, calls, server) = fixture(r#"{"tags":[],"summary":"Summary."}"#).await;
    let p = db.repositories().await.unwrap();
    let n = p
        .notes
        .create_with_relations(
            1,
            &NewNote {
                content: "x".repeat(100000),
                ..Default::default()
            },
            &Default::default(),
        )
        .await
        .unwrap();
    let s = org
        .generate(1, n.id as i32, None)
        .await
        .unwrap()
        .suggestion
        .unwrap();
    run(&db).await;
    run(&db).await;
    assert_eq!(
        org.get(1, n.id as i32)
            .await
            .unwrap()
            .suggestion
            .unwrap()
            .state,
        "failed"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ai_organization_dispatches WHERE id=?")
            .bind(s.id.to_string())
            .fetch_one(db.pool())
            .await
            .unwrap(),
        0
    );
    server.abort();
}
