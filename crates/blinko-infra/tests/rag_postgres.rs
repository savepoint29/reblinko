#[allow(dead_code)]
#[path = "../../../tests/support/ai_http.rs"]
mod support;
use blinko_core::ports::rag::RagRepository;
use blinko_infra::{
    config::AppConfig,
    jobs::{claim_next_job_for_kinds, mark_job_succeeded},
    postgres::Database,
    rag::{
        config::{self, Config},
        jobs::EmbeddingJobHandler,
        rebuild,
        repository::PostgresRagRepository,
    },
    worker::JobHandler,
};
use sqlx::PgPool;
use std::time::Duration;
use support::*;
async fn claim(pool: &PgPool, kind: &str) -> blinko_infra::jobs::ClaimedJob {
    claim_next_job_for_kinds(
        &mut pool.acquire().await.unwrap(),
        Duration::from_secs(60),
        &[kind.into()],
    )
    .await
    .unwrap()
    .expect("job")
}
async fn scan(pool: &PgPool) {
    let job = claim(pool, "embedding.rebuild").await;
    EmbeddingJobHandler::new(pool.clone())
        .handle(&job)
        .await
        .unwrap();
    assert!(
        mark_job_succeeded(&mut pool.acquire().await.unwrap(), job.lease())
            .await
            .unwrap()
    );
}
async fn fixture(pool: &PgPool, g: i64, status: u16, body: &str) -> MockServer {
    let server = mock_server(
        status,
        "application/json",
        "",
        Duration::ZERO,
        vec![bytes(body)],
        false,
    )
    .await;
    sqlx::query("UPDATE rag_generations SET base_url=$2 WHERE id=$1")
        .bind(g)
        .bind(&server.base_url)
        .execute(pool)
        .await
        .unwrap();
    server
}
const ONE: &str = r#"{"data":[{"index":0,"embedding":[1,0]}]}"#;
async fn embed(pool: &PgPool, g: i64) {
    let job = claim(pool, "embedding.upsert").await;
    let text: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=$1")
        .bind(job.payload["note_id"].as_i64().unwrap() as i32)
        .fetch_one(pool)
        .await
        .unwrap();
    let count = blinko_core::application::embedding::chunk_text(&text)
        .unwrap()
        .len();
    let body=serde_json::json!({"data": (0..count).map(|index|serde_json::json!({"index":index,"embedding":[1,0]})).collect::<Vec<_>>()}).to_string();
    let _server = fixture(pool, g, 200, &body).await;
    EmbeddingJobHandler::new(pool.clone())
        .handle(&job)
        .await
        .unwrap();
    assert!(
        mark_job_succeeded(&mut pool.acquire().await.unwrap(), job.lease())
            .await
            .unwrap()
    );
}
async fn active(pool: &PgPool) -> Option<i64> {
    sqlx::query_scalar("SELECT active_generation FROM rag_settings WHERE id=1")
        .fetch_one(pool)
        .await
        .unwrap()
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn atomic_revision_generation_ownership_and_recoverable_rebuild() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    sqlx::query("TRUNCATE note_embeddings,rag_work,jobs,notes,rag_generations CASCADE")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO rag_settings(id) VALUES (1) ON CONFLICT (id) DO UPDATE SET enabled=false,desired_generation=NULL,active_generation=NULL",
    )
    .execute(pool)
    .await
    .unwrap();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name) VALUES ('rag-owner') RETURNING id")
            .fetch_one(pool)
            .await
            .unwrap();
    let other: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name) VALUES ('rag-other') RETURNING id")
            .fetch_one(pool)
            .await
            .unwrap();
    let note: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES ('first'||repeat('x',1600), $1) RETURNING id",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    config::update(
        pool,
        Config {
            enabled: true,
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "model-a".into(),
            dimensions: 2,
            ..Config::default()
        },
        Some("synthetic-test-key".into()),
    )
    .await
    .unwrap();
    let g = rebuild::start(pool).await.unwrap();
    assert_eq!(active(pool).await, None);
    scan(pool).await;
    embed(pool, g).await;
    assert_eq!(active(pool).await, Some(g));
    let repo = PostgresRagRepository { pool: pool.clone() };
    assert_eq!(
        repo.search_owned(owner.into(), g, &[1., 0.], 5)
            .await
            .unwrap()
            .len(),
        3
    );
    assert!(
        repo.search_owned(other.into(), g, &[1., 0.], 5)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_embeddings WHERE generation_id=$1")
            .bind(g)
            .fetch_one(pool)
            .await
            .unwrap(),
        3
    );
    // Transaction rollback rolls back both revision and queue insertion.
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE notes SET content='rolled back' WHERE id=$1")
        .bind(note)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs")
            .fetch_one(pool)
            .await
            .unwrap(),
        before
    );
    sqlx::query("UPDATE notes SET content='second' WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    let old = claim(pool, "embedding.upsert").await;
    sqlx::query("UPDATE notes SET content='third' WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        repo.search_owned(owner.into(), g, &[1., 0.], 5)
            .await
            .unwrap()
            .is_empty()
    );
    embed(pool, g).await;
    EmbeddingJobHandler::new(pool.clone())
        .handle(&old)
        .await
        .unwrap();
    mark_job_succeeded(&mut pool.acquire().await.unwrap(), old.lease())
        .await
        .unwrap();
    let found = repo
        .search_owned(owner.into(), g, &[1., 0.], 5)
        .await
        .unwrap();
    assert_eq!(found[0].content, "third");
    // Same dimensions with a different model builds in isolation; failures preserve active index.
    config::update(
        pool,
        Config {
            enabled: true,
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "model-b".into(),
            dimensions: 2,
            ..Config::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        config::desired(pool).await.unwrap().api_key,
        "synthetic-test-key"
    );
    let candidate = rebuild::start(pool).await.unwrap();
    scan(pool).await;
    let mut failed = claim(pool, "embedding.upsert").await;
    failed.attempts = failed.max_attempts;
    let _fail = fixture(pool, candidate, 429, "secret provider body").await;
    assert!(
        EmbeddingJobHandler::new(pool.clone())
            .handle(&failed)
            .await
            .is_err()
    );
    sqlx::query("UPDATE jobs SET state='dead' WHERE id=$1")
        .bind(failed.id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(active(pool).await, Some(g));
    assert_eq!(
        config::generation(pool, candidate).await.unwrap().state,
        "failed"
    );
    assert_eq!(
        repo.search_owned(owner.into(), g, &[1., 0.], 5)
            .await
            .unwrap()[0]
            .content,
        "third"
    );
    assert_eq!(rebuild::resume(pool).await.unwrap(), candidate);
    embed(pool, candidate).await;
    assert_eq!(active(pool).await, Some(candidate));
    assert!(
        repo.search_owned(owner.into(), g, &[1., 0.], 5)
            .await
            .unwrap()
            .is_empty()
    );
    // Expired lease cannot publish, even if the provider returns a valid vector.
    sqlx::query("UPDATE notes SET content='fourth' WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    let stale = claim(pool, "embedding.upsert").await;
    sqlx::query("UPDATE jobs SET lease_expires_at=now()-interval '1 second' WHERE id=$1")
        .bind(stale.id)
        .execute(pool)
        .await
        .unwrap();
    let _valid = fixture(pool, candidate, 200, ONE).await;
    EmbeddingJobHandler::new(pool.clone())
        .handle(&stale)
        .await
        .unwrap();
    assert!(
        repo.search_owned(owner.into(), candidate, &[1., 0.], 5)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("UPDATE jobs SET lease_expires_at=now()+interval '1 minute' WHERE id=$1")
        .bind(stale.id)
        .execute(pool)
        .await
        .unwrap();
    let _valid2 = fixture(pool, candidate, 200, ONE).await;
    EmbeddingJobHandler::new(pool.clone())
        .handle(&stale)
        .await
        .unwrap();
    mark_job_succeeded(&mut pool.acquire().await.unwrap(), stale.lease())
        .await
        .unwrap();
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_embeddings WHERE note_id=$1")
            .bind(note)
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE notes SET \"isRecycle\"=false WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    let deleted = claim(pool, "embedding.upsert").await;
    sqlx::query("DELETE FROM notes WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    EmbeddingJobHandler::new(pool.clone())
        .handle(&deleted)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_embeddings WHERE note_id=$1")
            .bind(note)
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
    // A fresh handler resumes the persisted page cursor after a worker restart.
    sqlx::query("INSERT INTO notes(content,\"accountId\",\"isRecycle\") SELECT 'recycled', $1, true FROM generate_series(1,205)").bind(owner).execute(pool).await.unwrap();
    let paged = rebuild::start(pool).await.unwrap();
    scan(pool).await;
    let checkpoint = config::generation(pool, paged).await.unwrap();
    assert!(!checkpoint.scan_complete);
    assert!(checkpoint.scan_cursor > 0);
    assert_eq!(active(pool).await, Some(candidate));
    scan(pool).await;
    assert!(config::generation(pool, paged).await.unwrap().scan_complete);
    assert_eq!(active(pool).await, Some(paged));
    let cancelled = rebuild::start(pool).await.unwrap();
    rebuild::cancel(pool).await.unwrap();
    scan(pool).await;
    assert_eq!(
        config::generation(pool, cancelled).await.unwrap().state,
        "retired"
    );
    assert_eq!(active(pool).await, Some(paged));
    // A note inserted in an open transaction must commit before the generation
    // takes its max-id snapshot. This reproduces the formerly missed insert race.
    let mut writing = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO notes(content,\"accountId\") VALUES ('concurrent insert', $1)")
        .bind(owner)
        .execute(&mut *writing)
        .await
        .unwrap();
    let other_pool = pool.clone();
    let mut starting = tokio::spawn(async move { rebuild::start(&other_pool).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut starting)
            .await
            .is_err()
    );
    writing.commit().await.unwrap();
    let concurrent = starting.await.unwrap().unwrap();
    embed(pool, paged).await;
    scan(pool).await;
    scan(pool).await;
    embed(pool, concurrent).await;
    assert_eq!(active(pool).await, Some(concurrent));
    assert_eq!(
        repo.search_owned(owner.into(), concurrent, &[1., 0.], 5)
            .await
            .unwrap()[0]
            .content,
        "concurrent insert"
    );
    // Recover a final-attempt worker death with a still-pending checkpoint.
    let orphaned = rebuild::start(pool).await.unwrap();
    scan(pool).await;
    scan(pool).await;
    let died = claim(pool, "embedding.upsert").await;
    sqlx::query("UPDATE jobs SET state='dead',lease_expires_at=NULL WHERE id=$1")
        .bind(died.id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(rebuild::resume(pool).await.unwrap(), orphaned);
    embed(pool, orphaned).await;
    assert_eq!(active(pool).await, Some(orphaned));
    // Leave the shared isolated regression database with RAG disabled, so queue
    // tests for other domains cannot claim fixture embedding jobs afterwards.
    sqlx::query("UPDATE rag_settings SET enabled=false")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM jobs WHERE kind IN ('embedding.upsert','embedding.rebuild')")
        .execute(pool)
        .await
        .unwrap();
}
