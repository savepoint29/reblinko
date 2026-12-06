use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use blinko_compat::legacy_webhook::serialize_legacy_webhook;
use blinko_contract::jobs::{WEBHOOK_DELIVERY_JOB, WebhookDeliveryJobPayload};
use blinko_core::{AppError, AppResult};
use blinko_infra::{
    jobs::ClaimedJob,
    webhook::{DeliveryAttempt, WEBHOOK_RESPONSE_BODY_LIMIT},
    worker::{JobHandler, JobHandlerRegistry},
};
use hmac::{Hmac, Mac};
use reqwest::{Client, redirect::Policy};
use sha2::Sha256;
use uuid::Uuid;

use crate::DatabaseHandle;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct WebhookDeliveryHandler {
    database: DatabaseHandle,
    client: Client,
}

impl WebhookDeliveryHandler {
    pub fn new(database: DatabaseHandle, timeout: Duration) -> AppResult<Self> {
        let client = Client::builder()
            .redirect(Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|error| AppError::Configuration(format!("webhook HTTP client: {error}")))?;
        Ok(Self { database, client })
    }
}

pub fn register_webhook_job_handler(
    registry: &mut JobHandlerRegistry,
    database: DatabaseHandle,
    timeout: Duration,
) -> AppResult<()> {
    registry.register(
        WEBHOOK_DELIVERY_JOB,
        Arc::new(WebhookDeliveryHandler::new(database, timeout)?),
    )
}

#[async_trait]
impl JobHandler for WebhookDeliveryHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        let payload: WebhookDeliveryJobPayload = serde_json::from_value(job.payload.clone())
            .map_err(|error| {
                AppError::InvalidInput(format!("invalid webhook job payload: {error}"))
            })?;
        let event_id = Uuid::parse_str(&payload.event_id).map_err(|error| {
            AppError::InvalidInput(format!("invalid webhook event id: {error}"))
        })?;
        let context = self.database.load_delivery_context(event_id).await?;
        let body =
            serialize_legacy_webhook(&payload.data, &payload.webhook_type, &payload.activity_type)
                .map_err(|error| AppError::Internal(format!("serialize webhook body: {error}")))?;

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| {
                AppError::Internal(format!("system clock before unix epoch: {error}"))
            })?
            .as_secs()
            .to_string();
        let signed = format!("{timestamp}.{event_id}.{body}");
        let mut mac = HmacSha256::new_from_slice(context.secret.as_bytes())
            .map_err(|error| AppError::Internal(format!("initialize webhook HMAC: {error}")))?;
        mac.update(signed.as_bytes());
        let signature = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));

        let started = Instant::now();
        let response = self
            .client
            .post(&context.endpoint)
            .header("content-type", "application/json")
            .header("X-Blinko-Event-Id", event_id.to_string())
            .header("X-Blinko-Timestamp", &timestamp)
            .header("X-Blinko-Payload-Version", "1")
            .header("X-Blinko-Signature", signature)
            .body(body)
            .send()
            .await;

        let latency_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        match response {
            Ok(response) => {
                let status = response.status();
                let status_code = i32::from(status.as_u16());
                let response_body = bounded_response_body(response).await;
                if status.is_success() {
                    self.database
                        .record_delivery_attempt(
                            event_id,
                            DeliveryAttempt {
                                status: "succeeded",
                                attempts: job.attempts,
                                status_code: Some(status_code),
                                latency_ms: Some(latency_ms),
                                response_body: Some(&response_body),
                                last_error: None,
                                delivered: true,
                            },
                        )
                        .await?;
                    return Ok(());
                }

                let retryable = status.as_u16() == 429 || status.is_server_error();
                if retryable {
                    let final_attempt = job.attempts >= job.max_attempts;
                    let audit_status = if final_attempt { "dead" } else { "retrying" };
                    let message = format!("webhook endpoint returned HTTP {}", status.as_u16());
                    self.database
                        .record_delivery_attempt(
                            event_id,
                            DeliveryAttempt {
                                status: audit_status,
                                attempts: job.attempts,
                                status_code: Some(status_code),
                                latency_ms: Some(latency_ms),
                                response_body: Some(&response_body),
                                last_error: Some(&message),
                                delivered: false,
                            },
                        )
                        .await?;
                    return Err(AppError::unavailable("webhook delivery", message));
                }

                let message = format!(
                    "webhook endpoint returned permanent HTTP {}",
                    status.as_u16()
                );
                self.database
                    .record_delivery_attempt(
                        event_id,
                        DeliveryAttempt {
                            status: "permanent_failed",
                            attempts: job.attempts,
                            status_code: Some(status_code),
                            latency_ms: Some(latency_ms),
                            response_body: Some(&response_body),
                            last_error: Some(&message),
                            delivered: false,
                        },
                    )
                    .await?;
                Ok(())
            }
            Err(error) => {
                let final_attempt = job.attempts >= job.max_attempts;
                let audit_status = if final_attempt { "dead" } else { "retrying" };
                let message = error.to_string();
                self.database
                    .record_delivery_attempt(
                        event_id,
                        DeliveryAttempt {
                            status: audit_status,
                            attempts: job.attempts,
                            status_code: None,
                            latency_ms: Some(latency_ms),
                            response_body: None,
                            last_error: Some(&message),
                            delivered: false,
                        },
                    )
                    .await?;
                Err(AppError::unavailable("webhook delivery", message))
            }
        }
    }
}

// Never collect the complete remote body before applying the audit limit.
async fn bounded_response_body(mut response: reqwest::Response) -> String {
    let mut prefix = Vec::with_capacity(WEBHOOK_RESPONSE_BODY_LIMIT);
    while prefix.len() < WEBHOOK_RESPONSE_BODY_LIMIT {
        let Ok(Some(chunk)) = response.chunk().await else {
            break;
        };
        let remaining = WEBHOOK_RESPONSE_BODY_LIMIT - prefix.len();
        prefix.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    String::from_utf8_lossy(&prefix).into_owned()
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    #[tokio::test]
    async fn response_prefix_does_not_wait_for_unbounded_chunked_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .await
                .unwrap();
            // Send a prefix, then keep a much larger response open without its terminator.
            let body = "x".repeat(WEBHOOK_RESPONSE_BODY_LIMIT * 8);
            stream
                .write_all(format!("{:x}\r\n{}\r\n", body.len(), body).as_bytes())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let response = Client::new()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        let body = tokio::time::timeout(Duration::from_secs(1), bounded_response_body(response))
            .await
            .expect("must stop reading at the byte limit");
        assert_eq!(body, "x".repeat(WEBHOOK_RESPONSE_BODY_LIMIT));
        server.abort();
    }
}
