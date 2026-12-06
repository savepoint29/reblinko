use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use blinko_infra::{
    config::AppConfig,
    jobs::RetryPolicy,
    postgres::Database,
    webhook::{enqueue_note_webhook, update_webhook_config},
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick},
};
use blinko_native::webhook::register_webhook_job_handler;
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;
use sqlx::PgPool;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn p5_webhook_native_delivery_contract() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");
    cleanup(database.pool()).await;

    let (endpoint, captured) = mock_server(vec![200, 500, 200, 400, 500]).await;
    update_webhook_config(
        database.pool(),
        Some(endpoint.clone()),
        Some("native-webhook-secret".to_owned()),
        true,
    )
    .await
    .expect("enable webhook");

    let mut registry = JobHandlerRegistry::new();
    register_webhook_job_handler(
        &mut registry,
        blinko_native::DatabaseHandle::Postgres(database.pool().clone()),
        Duration::from_secs(2),
    )
    .expect("register webhook handler");

    let config = WorkerConfig {
        poll_interval: Duration::from_millis(1),
        lease_duration: Duration::from_secs(2),
        heartbeat_interval: Duration::from_millis(100),
        shutdown_grace: Duration::from_secs(1),
        retry_policy: RetryPolicy {
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        },
    };

    let success_event = enqueue_event(database.pool(), 5).await;
    assert!(matches!(
        worker_tick(database.pool(), &registry, config)
            .await
            .expect("200 tick"),
        WorkerTick::Succeeded(_)
    ));
    assert_eq!(
        delivery_status(database.pool(), success_event).await,
        "succeeded"
    );

    let retry_event = enqueue_event(database.pool(), 5).await;
    assert!(matches!(
        worker_tick(database.pool(), &registry, config)
            .await
            .expect("500 tick"),
        WorkerTick::Retried(_)
    ));
    assert_eq!(
        delivery_status(database.pool(), retry_event).await,
        "retrying"
    );
    let (rotated_endpoint, rotated_requests) = mock_server(vec![200]).await;
    update_webhook_config(
        database.pool(),
        Some(rotated_endpoint),
        Some("rotated-webhook-secret".into()),
        true,
    )
    .await
    .unwrap();
    assert!(matches!(
        worker_tick(database.pool(), &registry, config)
            .await
            .expect("retry 200 tick"),
        WorkerTick::Succeeded(_)
    ));
    assert_eq!(
        delivery_status(database.pool(), retry_event).await,
        "succeeded"
    );

    // The retry went to the original subscription; a new event uses the rotated one.
    let new_event = enqueue_event(database.pool(), 5).await;
    assert!(matches!(
        worker_tick(database.pool(), &registry, config)
            .await
            .unwrap(),
        WorkerTick::Succeeded(_)
    ));
    {
        let requests = rotated_requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        let timestamp = request.header("x-blinko-timestamp").unwrap();
        assert_eq!(
            request.header("x-blinko-signature").unwrap(),
            signature(
                "rotated-webhook-secret",
                &timestamp,
                new_event,
                &request.body
            )
        );
    }
    update_webhook_config(
        database.pool(),
        Some(endpoint),
        Some("native-webhook-secret".into()),
        true,
    )
    .await
    .unwrap();
    let permanent_event = enqueue_event(database.pool(), 5).await;
    assert!(matches!(
        worker_tick(database.pool(), &registry, config)
            .await
            .expect("400 tick"),
        WorkerTick::Succeeded(_)
    ));
    assert_eq!(
        delivery_status(database.pool(), permanent_event).await,
        "permanent_failed"
    );

    let dead_event = enqueue_event(database.pool(), 1).await;
    assert!(matches!(
        worker_tick(database.pool(), &registry, config)
            .await
            .expect("final 500 tick"),
        WorkerTick::Dead(_)
    ));
    assert_eq!(delivery_status(database.pool(), dead_event).await, "dead");
    assert_eq!(
        job_state_for_event(database.pool(), dead_event).await,
        "dead"
    );

    let requests = captured.lock().expect("captured requests");
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[1].body, requests[2].body);
    for request in &requests[1..3] {
        assert_eq!(
            request.header("x-blinko-event-id").unwrap(),
            retry_event.to_string()
        );
        assert_eq!(
            request.header("x-blinko-signature").unwrap(),
            signature(
                "native-webhook-secret",
                &request.header("x-blinko-timestamp").unwrap(),
                retry_event,
                &request.body
            )
        );
    }
    let first = &requests[0];
    assert_eq!(
        first.body,
        r#"{"data":{"content":"synthetic","id":101},"webhookType":"create","activityType":"blinko.note.create"}"#
    );
    let event_header = first.header("x-blinko-event-id").expect("event header");
    assert_eq!(event_header, success_event.to_string());
    assert_eq!(
        first.header("x-blinko-payload-version").as_deref(),
        Some("1")
    );
    let timestamp = first.header("x-blinko-timestamp").expect("timestamp");
    assert!(timestamp.parse::<u64>().is_ok());
    let expected = signature(
        "native-webhook-secret",
        &timestamp,
        success_event,
        &first.body,
    );
    assert_eq!(
        first.header("x-blinko-signature").as_deref(),
        Some(expected.as_str())
    );
}

async fn enqueue_event(pool: &PgPool, max_attempts: i32) -> Uuid {
    let mut tx = pool.begin().await.expect("begin enqueue");
    let event_id = enqueue_note_webhook(
        &mut tx,
        "create",
        "blinko.note.create",
        json!({"id": 101, "content": "synthetic"}),
    )
    .await
    .expect("enqueue webhook")
    .expect("enabled webhook event");
    if max_attempts != 5 {
        sqlx::query(
            r#"
            UPDATE jobs SET max_attempts = $2
            WHERE id = (SELECT job_id FROM webhook_deliveries WHERE event_id = $1)
            "#,
        )
        .bind(event_id)
        .bind(max_attempts)
        .execute(&mut *tx)
        .await
        .expect("override max attempts");
    }
    tx.commit().await.expect("commit enqueue");
    event_id
}

async fn delivery_status(pool: &PgPool, event_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM webhook_deliveries WHERE event_id = $1")
        .bind(event_id)
        .fetch_one(pool)
        .await
        .expect("delivery status")
}

async fn job_state_for_event(pool: &PgPool, event_id: Uuid) -> String {
    sqlx::query_scalar(
        r#"
        SELECT j.state
        FROM jobs j
        JOIN webhook_deliveries d ON d.job_id = j.id
        WHERE d.event_id = $1
        "#,
    )
    .bind(event_id)
    .fetch_one(pool)
    .await
    .expect("job state")
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    headers: Vec<(String, String)>,
    body: String,
}

impl CapturedRequest {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    }
}

async fn mock_server(statuses: Vec<u16>) -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let address = listener.local_addr().expect("mock address");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_task = captured.clone();

    tokio::spawn(async move {
        for status in statuses {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4096];
            let header_end = loop {
                let count = stream.read(&mut chunk).await.expect("read request");
                if count == 0 {
                    panic!("request closed before headers");
                }
                buffer.extend_from_slice(&chunk[..count]);
                if let Some(index) = find_bytes(&buffer, b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers_text =
                String::from_utf8(buffer[..header_end].to_vec()).expect("headers utf8");
            let content_length = headers_text
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().expect("content length"))
                })
                .unwrap_or(0);
            while buffer.len() < header_end + content_length {
                let count = stream.read(&mut chunk).await.expect("read body");
                if count == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..count]);
            }
            let headers = headers_text
                .lines()
                .skip(1)
                .filter_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    Some((name.trim().to_owned(), value.trim().to_owned()))
                })
                .collect();
            let body = String::from_utf8(buffer[header_end..header_end + content_length].to_vec())
                .expect("body utf8");
            captured_task
                .lock()
                .expect("capture lock")
                .push(CapturedRequest { headers, body });

            let reason = match status {
                200 => "OK",
                400 => "Bad Request",
                500 => "Internal Server Error",
                _ => "Status",
            };
            let response_body = format!("status-{status}");
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        }
    });

    (format!("http://{address}/hook"), captured)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn signature(secret: &str, timestamp: &str, event_id: Uuid, body: &str) -> String {
    let signed = format!("{timestamp}.{event_id}.{body}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC key");
    mac.update(signed.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

async fn cleanup(pool: &PgPool) {
    sqlx::query("DELETE FROM webhook_deliveries")
        .execute(pool)
        .await
        .expect("clear deliveries");
    sqlx::query("DELETE FROM jobs")
        .execute(pool)
        .await
        .expect("clear jobs");
    sqlx::query("UPDATE webhook_config SET endpoint = NULL, secret = NULL, enabled = FALSE")
        .execute(pool)
        .await
        .expect("reset config");
}
