use std::time::Duration;

use blinko_contract::jobs::JobSpec;
use blinko_infra::{
    config::AppConfig,
    jobs::{
        ClaimedJob, EnqueueOptions, JobDisposition, JobLease, RetryPolicy,
        claim_next_job_for_kinds, enqueue_job_with_options, heartbeat_job, mark_job_dead,
        mark_job_succeeded, recover_expired_final_attempts, retry_or_dead_letter_job,
    },
    postgres::Database,
};
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn p5_job_queue_core_contract() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    let namespace = format!("p5.1.{}", Uuid::new_v4());
    let enqueue_kind = format!("{namespace}.enqueue");
    let concurrent_kind = format!("{namespace}.concurrent");
    let retry_kind = format!("{namespace}.retry");
    let final_kind = format!("{namespace}.final");
    let expired_kind = format!("{namespace}.expired");
    let expired_final_kind = format!("{namespace}.expired-final");

    // Enqueue persists queue metadata and a repeated idempotency key returns
    // the original logical job rather than creating duplicate work.
    let enqueue_job = JobSpec::new(&enqueue_kind, json!({"value": 1}));
    let options = EnqueueOptions {
        payload_version: 3,
        max_attempts: 7,
        idempotency_key: Some(format!("{namespace}:enqueue")),
    };
    let mut connection = database.pool().acquire().await.expect("connection");
    let enqueue_id = enqueue_job_with_options(&mut connection, &enqueue_job, &options)
        .await
        .expect("enqueue");
    let duplicate_id = enqueue_job_with_options(&mut connection, &enqueue_job, &options)
        .await
        .expect("duplicate enqueue");
    assert_eq!(enqueue_id, duplicate_id);

    let row: (String, serde_json::Value, i32, i32, Option<String>) = sqlx::query_as(
        r#"
        SELECT kind, payload, payload_version, max_attempts, idempotency_key
        FROM jobs
        WHERE id = $1
        "#,
    )
    .bind(enqueue_id)
    .fetch_one(database.pool())
    .await
    .expect("enqueued row");
    assert_eq!(row.0, enqueue_kind);
    assert_eq!(row.1, json!({"value": 1}));
    assert_eq!(row.2, 3);
    assert_eq!(row.3, 7);
    assert_eq!(row.4, options.idempotency_key);

    // Two independent PostgreSQL connections must not claim the same row.
    for ordinal in 0..2 {
        let job = JobSpec::new(&concurrent_kind, json!({"ordinal": ordinal}));
        let opts = EnqueueOptions {
            idempotency_key: Some(format!("{namespace}:concurrent:{ordinal}")),
            ..EnqueueOptions::default()
        };
        enqueue_job_with_options(&mut connection, &job, &opts)
            .await
            .expect("enqueue concurrent job");
    }
    drop(connection);

    let mut first_connection = database.pool().acquire().await.expect("first connection");
    let mut second_connection = database.pool().acquire().await.expect("second connection");
    let kinds = vec![concurrent_kind.clone()];
    let (first, second) = tokio::join!(
        claim_next_job_for_kinds(&mut first_connection, Duration::from_secs(30), &kinds),
        claim_next_job_for_kinds(&mut second_connection, Duration::from_secs(30), &kinds)
    );
    let first = first.expect("first claim").expect("first job");
    let second = second.expect("second claim").expect("second job");
    assert_ne!(first.id, second.id);
    assert_eq!(first.attempts, 1);
    assert_eq!(second.attempts, 1);
    assert_eq!(first.lease_generation, 1);
    assert_eq!(second.lease_generation, 1);

    // Heartbeat extends only the current lease; stale token/generation are fenced.
    let before_heartbeat = first.lease_expires_at_millis;
    assert!(
        heartbeat_job(
            &mut first_connection,
            first.lease(),
            Duration::from_secs(60)
        )
        .await
        .expect("heartbeat")
    );
    let after_heartbeat: i64 = sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM lease_expires_at) * 1000)::BIGINT FROM jobs WHERE id = $1",
    )
    .bind(first.id)
    .fetch_one(&mut *first_connection)
    .await
    .expect("lease expiry");
    assert!(after_heartbeat > before_heartbeat);

    let stale_token = JobLease {
        lock_token: Uuid::new_v4(),
        ..first.lease()
    };
    assert!(
        !heartbeat_job(&mut first_connection, stale_token, Duration::from_secs(60))
            .await
            .expect("stale token heartbeat")
    );
    let stale_generation = JobLease {
        lease_generation: first.lease_generation - 1,
        ..first.lease()
    };
    assert!(
        !mark_job_succeeded(&mut first_connection, stale_generation)
            .await
            .expect("stale generation completion")
    );
    assert!(
        !mark_job_dead(&mut first_connection, stale_token, "stale worker")
            .await
            .expect("stale token dead-letter")
    );
    assert!(
        mark_job_succeeded(&mut first_connection, first.lease())
            .await
            .expect("current owner completion")
    );
    assert!(
        mark_job_succeeded(&mut second_connection, second.lease())
            .await
            .expect("second completion")
    );
    assert!(
        claim_next_job_for_kinds(&mut first_connection, Duration::from_secs(30), &kinds)
            .await
            .expect("claim after success")
            .is_none()
    );

    // Retry returns to pending with a future availability, then can be claimed
    // again after the delay window.
    let retry_job = JobSpec::new(&retry_kind, json!({"retry": true}));
    let retry_options = EnqueueOptions {
        max_attempts: 3,
        idempotency_key: Some(format!("{namespace}:retry")),
        ..EnqueueOptions::default()
    };
    let retry_id = enqueue_job_with_options(&mut first_connection, &retry_job, &retry_options)
        .await
        .expect("enqueue retry job");
    let retry_kinds = vec![retry_kind.clone()];
    let retry_claim =
        claim_next_job_for_kinds(&mut first_connection, Duration::from_secs(30), &retry_kinds)
            .await
            .expect("retry claim")
            .expect("retry job");
    assert_eq!(retry_claim.id, retry_id);

    let retry_policy = RetryPolicy {
        base_delay: Duration::from_secs(5),
        max_delay: Duration::from_secs(30),
    };
    assert_eq!(
        retry_or_dead_letter_job(
            &mut first_connection,
            &retry_claim,
            "temporary failure",
            retry_policy,
        )
        .await
        .expect("schedule retry"),
        Some(JobDisposition::Pending)
    );
    let pending: (String, bool, Option<Uuid>, Option<String>) = sqlx::query_as(
        r#"
        SELECT
            state,
            available_at > now(),
            lock_token,
            last_error
        FROM jobs
        WHERE id = $1
        "#,
    )
    .bind(retry_id)
    .fetch_one(&mut *first_connection)
    .await
    .expect("pending retry row");
    assert_eq!(pending.0, "pending");
    assert!(pending.1);
    assert_eq!(pending.2, None);
    assert_eq!(pending.3.as_deref(), Some("temporary failure"));
    assert!(
        claim_next_job_for_kinds(&mut first_connection, Duration::from_secs(30), &retry_kinds)
            .await
            .expect("early retry claim")
            .is_none()
    );

    sqlx::query("UPDATE jobs SET available_at = now() - interval '1 second' WHERE id = $1")
        .bind(retry_id)
        .execute(&mut *first_connection)
        .await
        .expect("make retry available");
    let retry_claim_2 =
        claim_next_job_for_kinds(&mut first_connection, Duration::from_secs(30), &retry_kinds)
            .await
            .expect("second retry claim")
            .expect("second retry job");
    assert_eq!(retry_claim_2.attempts, 2);
    assert!(retry_claim_2.lease_generation > retry_claim.lease_generation);
    assert!(
        mark_job_succeeded(&mut first_connection, retry_claim_2.lease())
            .await
            .expect("finish retried job")
    );

    // An ordinary handler failure on the final allowed attempt dead-letters.
    let final_job = JobSpec::new(&final_kind, json!({"final": true}));
    let final_options = EnqueueOptions {
        max_attempts: 1,
        idempotency_key: Some(format!("{namespace}:final")),
        ..EnqueueOptions::default()
    };
    let final_id = enqueue_job_with_options(&mut first_connection, &final_job, &final_options)
        .await
        .expect("enqueue final job");
    let final_kinds = vec![final_kind.clone()];
    let final_claim =
        claim_next_job_for_kinds(&mut first_connection, Duration::from_secs(30), &final_kinds)
            .await
            .expect("final claim")
            .expect("final job");
    assert_eq!(
        retry_or_dead_letter_job(
            &mut first_connection,
            &final_claim,
            "permanent failure",
            retry_policy,
        )
        .await
        .expect("dead-letter final job"),
        Some(JobDisposition::Dead)
    );
    let final_state: String = sqlx::query_scalar("SELECT state FROM jobs WHERE id = $1")
        .bind(final_id)
        .fetch_one(&mut *first_connection)
        .await
        .expect("final state");
    assert_eq!(final_state, "dead");
    assert!(
        claim_next_job_for_kinds(&mut first_connection, Duration::from_secs(30), &final_kinds)
            .await
            .expect("claim dead job")
            .is_none()
    );

    // An expired non-final lease is reclaimable. The old owner is fenced by
    // both token and generation after reclamation.
    let expired_job = JobSpec::new(&expired_kind, json!({"expired": true}));
    let expired_options = EnqueueOptions {
        max_attempts: 3,
        idempotency_key: Some(format!("{namespace}:expired")),
        ..EnqueueOptions::default()
    };
    let expired_id =
        enqueue_job_with_options(&mut first_connection, &expired_job, &expired_options)
            .await
            .expect("enqueue expired job");
    let expired_kinds = vec![expired_kind.clone()];
    let old_claim = claim_next_job_for_kinds(
        &mut first_connection,
        Duration::from_secs(30),
        &expired_kinds,
    )
    .await
    .expect("old claim")
    .expect("old claimed job");
    sqlx::query("UPDATE jobs SET lease_expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(expired_id)
        .execute(&mut *first_connection)
        .await
        .expect("expire lease");
    let reclaimed = claim_next_job_for_kinds(
        &mut second_connection,
        Duration::from_secs(30),
        &expired_kinds,
    )
    .await
    .expect("reclaim")
    .expect("reclaimed job");
    assert_eq!(reclaimed.id, expired_id);
    assert_eq!(reclaimed.attempts, 2);
    assert!(reclaimed.lease_generation > old_claim.lease_generation);
    assert_ne!(reclaimed.lock_token, old_claim.lock_token);
    assert!(
        !mark_job_succeeded(&mut first_connection, old_claim.lease())
            .await
            .expect("stale owner completion")
    );
    assert!(
        mark_job_succeeded(&mut second_connection, reclaimed.lease())
            .await
            .expect("reclaimed owner completion")
    );

    // A final-attempt expired lease is not claimable again and is recovered
    // to dead with the frozen diagnostic.
    let expired_final_job = JobSpec::new(&expired_final_kind, json!({"expired_final": true}));
    let expired_final_options = EnqueueOptions {
        max_attempts: 1,
        idempotency_key: Some(format!("{namespace}:expired-final")),
        ..EnqueueOptions::default()
    };
    let expired_final_id = enqueue_job_with_options(
        &mut first_connection,
        &expired_final_job,
        &expired_final_options,
    )
    .await
    .expect("enqueue expired final job");
    let expired_final_kinds = vec![expired_final_kind.clone()];
    let expired_final_claim = claim_next_job_for_kinds(
        &mut first_connection,
        Duration::from_secs(30),
        &expired_final_kinds,
    )
    .await
    .expect("expired final claim")
    .expect("expired final job");
    assert_eq!(expired_final_claim.attempts, 1);
    sqlx::query("UPDATE jobs SET lease_expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(expired_final_id)
        .execute(&mut *first_connection)
        .await
        .expect("expire final lease");
    assert!(
        claim_next_job_for_kinds(
            &mut second_connection,
            Duration::from_secs(30),
            &expired_final_kinds
        )
        .await
        .expect("final expired claim")
        .is_none()
    );
    assert!(
        recover_expired_final_attempts(&mut second_connection)
            .await
            .expect("recover final expired")
            >= 1
    );
    let expired_final_row: (String, Option<String>) =
        sqlx::query_as("SELECT state, last_error FROM jobs WHERE id = $1")
            .bind(expired_final_id)
            .fetch_one(&mut *first_connection)
            .await
            .expect("expired final row");
    assert_eq!(expired_final_row.0, "dead");
    assert_eq!(
        expired_final_row.1.as_deref(),
        Some("lease expired after final attempt")
    );

    drop(second_connection);
    cleanup(&mut first_connection, &namespace).await;
}

async fn cleanup(connection: &mut sqlx::PgConnection, namespace: &str) {
    sqlx::query("DELETE FROM jobs WHERE kind LIKE $1")
        .bind(format!("{namespace}.%"))
        .execute(connection)
        .await
        .expect("cleanup P5.1 jobs");
}

// Keep the public claim result type referenced here so accidental removal from
// the queue API is caught by this integration-test target.
fn _assert_claimed_job_is_public(_: ClaimedJob) {}

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn beta_job_status_is_bounded_and_preserves_private_queue_data() {
    use blinko_core::ports::job_status::JobStatusRepository;
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let namespace = format!("p9.status.{}", Uuid::new_v4());
    sqlx::query("INSERT INTO jobs(kind,payload,last_error,state) SELECT $1, '{\"secret\":\"private-credential\"}'::jsonb, 'private endpoint', 'dead' FROM generate_series(1,105)").bind(&namespace).execute(database.pool()).await.unwrap();
    let status = blinko_infra::jobs::StatusRepository(database.pool().clone())
        .status()
        .await
        .unwrap();
    assert_eq!(status.recent.len(), 100);
    assert!(status.counts["dead"] >= 105);
    assert!(status.recent.windows(2).all(|rows| rows[0].id > rows[1].id));
    assert!(
        status
            .recent
            .iter()
            .all(|row| row.kind == namespace && row.state == "dead")
    );
    let secrets: (i64,) = sqlx::query_as("SELECT count(*) FROM jobs WHERE kind=$1 AND payload->>'secret'='private-credential' AND last_error='private endpoint'").bind(&namespace).fetch_one(database.pool()).await.unwrap();
    assert_eq!(secrets.0, 105);
    sqlx::query("DELETE FROM jobs WHERE kind=$1")
        .bind(&namespace)
        .execute(database.pool())
        .await
        .unwrap();
}
