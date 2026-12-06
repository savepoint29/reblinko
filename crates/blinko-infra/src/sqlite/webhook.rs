//! Webhook configuration, outbox and delivery audit for the SQLite backend.
//!
//! PostgreSQL keeps these in `webhook_config` and `webhook_deliveries`. The rules
//! are the same and are not re-invented here: an enabled webhook needs an http(s)
//! endpoint and a non-empty secret, the destination and signing key are frozen per
//! delivery, and the outbox row plus its job are written in the same transaction
//! as the note change that caused them.
//!
//! Two storage differences are deliberate:
//!
//! - `event_id` is TEXT. SQLite has no UUID type, and a BLOB would make the value
//!   unreadable from `sqlite3`; the lowercase hyphenated form is used everywhere
//!   and parsed back at the boundary.
//! - every time column is INTEGER epoch milliseconds, as in the rest of this
//!   backend. `record_delivery_attempt` takes one clock reading and uses it for
//!   both `delivered_at` and `updated_at`, so the two cannot disagree.

use blinko_contract::jobs::{WebhookDeliveryJobPayload, webhook_delivery_job};
use blinko_core::{AppError, AppResult};
use serde_json::Value;
use sqlx::{Sqlite, SqlitePool};
use uuid::Uuid;

use crate::webhook::{
    DeliveryAttempt, WEBHOOK_MAX_ATTEMPTS, WEBHOOK_PAYLOAD_VERSION, WebhookConfig,
    WebhookDeliveryContext, truncate_response_body, validate_endpoint,
};

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite webhook", error.to_string())
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn event_key(event_id: Uuid) -> String {
    event_id.to_string()
}

/// The same validation as PostgreSQL's `update_webhook_config`, factored out so
/// the "enabled" and "disabled but still configured" branches cannot drift.
fn validate_next(endpoint: Option<&str>, secret: Option<&str>, enabled: bool) -> AppResult<()> {
    if enabled {
        let endpoint = endpoint
            .ok_or_else(|| AppError::InvalidInput("webhook endpoint is required".to_owned()))?;
        validate_endpoint(endpoint)?;
        if secret.is_none_or(|value| value.trim().is_empty()) {
            return Err(AppError::InvalidInput(
                "webhook secret must not be empty when webhook is enabled".to_owned(),
            ));
        }
    } else if let Some(endpoint) = endpoint
        && !endpoint.trim().is_empty()
    {
        validate_endpoint(endpoint)?;
    }
    Ok(())
}

pub async fn load_webhook_config(pool: &SqlitePool) -> AppResult<WebhookConfig> {
    sqlx::query_as::<Sqlite, WebhookConfig>(
        r#"SELECT "endpoint","secret","enabled" FROM "webhook_config" WHERE "id" = 1"#,
    )
    .fetch_one(pool)
    .await
    .map_err(db)
}

/// Replaces the fields the caller supplied and leaves the others untouched, which
/// is what the PUT form allows. `BEGIN IMMEDIATE` is the read-modify-write lock:
/// a deferred transaction would let two concurrent updates both read the old row.
pub async fn update_webhook_config(
    pool: &SqlitePool,
    endpoint: Option<String>,
    secret: Option<String>,
    enabled: bool,
) -> AppResult<WebhookConfig> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
    let current = sqlx::query_as::<Sqlite, WebhookConfig>(
        r#"SELECT "endpoint","secret","enabled" FROM "webhook_config" WHERE "id" = 1"#,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;

    let next_endpoint = endpoint.or(current.endpoint);
    let next_secret = secret.or(current.secret);
    validate_next(next_endpoint.as_deref(), next_secret.as_deref(), enabled)?;

    let updated = sqlx::query_as::<Sqlite, WebhookConfig>(
        r#"UPDATE "webhook_config"
              SET "endpoint" = ?, "secret" = ?, "enabled" = ?, "updated_at" = ?
            WHERE "id" = 1
        RETURNING "endpoint","secret","enabled""#,
    )
    .bind(next_endpoint)
    .bind(next_secret)
    .bind(enabled)
    .bind(now_millis())
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;

    tx.commit().await.map_err(db)?;
    Ok(updated)
}

/// Writes the outbox row and the delivery job inside the caller's transaction.
///
/// Must not open its own transaction: the note write and this insert have to be
/// all-or-nothing, exactly as the PostgreSQL implementation does.
pub async fn enqueue_note_webhook(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    webhook_type: &str,
    activity_type: &str,
    data: Value,
) -> AppResult<Option<Uuid>> {
    let config = sqlx::query_as::<Sqlite, WebhookConfig>(
        r#"SELECT "endpoint","secret","enabled" FROM "webhook_config" WHERE "id" = 1"#,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;

    if !config.enabled {
        return Ok(None);
    }

    let endpoint = config
        .endpoint
        .as_deref()
        .ok_or_else(|| AppError::InvalidInput("enabled webhook is missing endpoint".to_owned()))?;
    validate_endpoint(endpoint)?;
    if !config.has_secret() {
        return Err(AppError::InvalidInput(
            "enabled webhook is missing secret".to_owned(),
        ));
    }

    let event_id = Uuid::new_v4();
    let now = now_millis();
    sqlx::query::<Sqlite>(
        r#"INSERT INTO "webhook_deliveries"(
               "event_id","webhook_type","activity_type","endpoint","signing_secret",
               "status","created_at","updated_at"
           ) VALUES(?,?,?,?,?,'pending',?,?)"#,
    )
    .bind(event_key(event_id))
    .bind(webhook_type)
    .bind(activity_type)
    .bind(endpoint)
    .bind(config.secret.as_deref())
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    let payload = WebhookDeliveryJobPayload {
        event_id: event_key(event_id),
        webhook_type: webhook_type.to_owned(),
        activity_type: activity_type.to_owned(),
        data,
    };
    let job = webhook_delivery_job(payload);
    let job_id: i64 = sqlx::query_scalar::<Sqlite, i64>(
        r#"INSERT INTO "jobs"(
               "kind","payload","payload_version","max_attempts","idempotency_key",
               "available_at","created_at","updated_at"
           ) VALUES(?,?,?,?,?,?,?,?)
           RETURNING "id""#,
    )
    .bind(job.kind)
    .bind(job.payload.to_string())
    .bind(WEBHOOK_PAYLOAD_VERSION)
    .bind(WEBHOOK_MAX_ATTEMPTS)
    .bind(format!("webhook.delivery:{event_id}"))
    .bind(now)
    .bind(now)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;

    sqlx::query::<Sqlite>(
        r#"UPDATE "webhook_deliveries" SET "job_id" = ?, "updated_at" = ? WHERE "event_id" = ?"#,
    )
    .bind(job_id)
    .bind(now)
    .bind(event_key(event_id))
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    Ok(Some(event_id))
}

pub async fn load_delivery_context(
    pool: &SqlitePool,
    event_id: Uuid,
) -> AppResult<WebhookDeliveryContext> {
    sqlx::query_as::<Sqlite, WebhookDeliveryContext>(
        r#"SELECT "endpoint", "signing_secret" AS "secret"
             FROM "webhook_deliveries"
            WHERE "event_id" = ?
              AND "signing_secret" IS NOT NULL
              AND trim("signing_secret") <> ''"#,
    )
    .bind(event_key(event_id))
    .fetch_optional(pool)
    .await
    .map_err(db)?
    .ok_or_else(|| {
        AppError::InvalidInput("webhook delivery has no usable signing secret".to_owned())
    })
}

pub async fn record_delivery_attempt(
    pool: &SqlitePool,
    event_id: Uuid,
    attempt: DeliveryAttempt<'_>,
) -> AppResult<()> {
    let response_body = attempt.response_body.map(truncate_response_body);
    let now = now_millis();
    let result = sqlx::query::<Sqlite>(
        r#"UPDATE "webhook_deliveries"
              SET "status" = ?, "attempts" = ?, "status_code" = ?, "latency_ms" = ?,
                  "response_body" = ?, "last_error" = ?,
                  "delivered_at" = CASE WHEN ? THEN ? ELSE "delivered_at" END,
                  "updated_at" = ?
            WHERE "event_id" = ?"#,
    )
    .bind(attempt.status)
    .bind(attempt.attempts)
    .bind(attempt.status_code)
    .bind(attempt.latency_ms)
    .bind(response_body)
    .bind(attempt.last_error)
    .bind(attempt.delivered)
    .bind(now)
    .bind(now)
    .bind(event_key(event_id))
    .execute(pool)
    .await
    .map_err(db)?;

    if result.rows_affected() != 1 {
        return Err(AppError::NotFound(
            "webhook delivery event not found".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::schema;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in schema::ALL.iter().chain(schema::WEBHOOK_SLICE.iter()) {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        pool
    }

    async fn enabled(pool: &SqlitePool) {
        update_webhook_config(
            pool,
            Some("https://example.test/hook".to_owned()),
            Some("s3cret".to_owned()),
            true,
        )
        .await
        .expect("enable webhook");
    }

    #[tokio::test]
    async fn the_default_configuration_is_disabled() {
        let pool = pool().await;
        let config = load_webhook_config(&pool).await.expect("config");
        assert_eq!(config.endpoint, None);
        assert_eq!(config.secret, None);
        assert!(!config.enabled);
    }

    #[tokio::test]
    async fn enabling_requires_an_endpoint_and_a_secret() {
        let pool = pool().await;

        let missing_endpoint = update_webhook_config(&pool, None, Some("s".into()), true)
            .await
            .expect_err("endpoint required");
        assert!(
            missing_endpoint
                .to_string()
                .contains("endpoint is required")
        );

        let missing_secret =
            update_webhook_config(&pool, Some("https://example.test/hook".into()), None, true)
                .await
                .expect_err("secret required");
        assert!(
            missing_secret
                .to_string()
                .contains("secret must not be empty")
        );

        let bad_scheme = update_webhook_config(
            &pool,
            Some("ftp://example.test/hook".into()),
            Some("s".into()),
            true,
        )
        .await
        .expect_err("http(s) only");
        assert!(bad_scheme.to_string().contains("http or https"));
    }

    #[tokio::test]
    async fn an_enabled_webhook_freezes_the_destination_and_key_per_event() {
        let pool = pool().await;
        enabled(&pool).await;

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.expect("tx");
        let event = enqueue_note_webhook(
            &mut tx,
            "create",
            "blinko.note.create",
            serde_json::json!({"id": 1}),
        )
        .await
        .expect("enqueue")
        .expect("an event");
        tx.commit().await.expect("commit");

        // Rotate the configuration after the event was queued: the event must keep
        // the destination and key it was created with.
        update_webhook_config(
            &pool,
            Some("https://rotated.test/hook".into()),
            Some("rotated".into()),
            true,
        )
        .await
        .expect("rotate");

        let context = load_delivery_context(&pool, event).await.expect("context");
        assert_eq!(context.endpoint, "https://example.test/hook");
        assert_eq!(context.secret, "s3cret");

        let (kind, max_attempts, key): (String, i64, String) =
            sqlx::query_as(r#"SELECT "kind","max_attempts","idempotency_key" FROM "jobs""#)
                .fetch_one(&pool)
                .await
                .expect("job");
        assert_eq!(kind, "webhook.delivery");
        assert_eq!(max_attempts, i64::from(WEBHOOK_MAX_ATTEMPTS));
        assert_eq!(key, format!("webhook.delivery:{event}"));
    }

    #[tokio::test]
    async fn recording_an_attempt_marks_the_delivery_done() {
        let pool = pool().await;
        enabled(&pool).await;

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.expect("tx");
        let event = enqueue_note_webhook(
            &mut tx,
            "update",
            "blinko.note.update",
            serde_json::json!({}),
        )
        .await
        .expect("enqueue")
        .expect("event");
        tx.commit().await.expect("commit");

        record_delivery_attempt(
            &pool,
            event,
            DeliveryAttempt {
                status: "succeeded",
                attempts: 1,
                status_code: Some(200),
                latency_ms: Some(12),
                response_body: Some("ok"),
                last_error: None,
                delivered: true,
            },
        )
        .await
        .expect("record");

        let (status, delivered_at, body): (String, Option<i64>, Option<String>) = sqlx::query_as(
            r#"SELECT "status","delivered_at","response_body"
                     FROM "webhook_deliveries" WHERE "event_id" = ?"#,
        )
        .bind(event.to_string())
        .fetch_one(&pool)
        .await
        .expect("delivery");
        assert_eq!(status, "succeeded");
        assert!(delivered_at.is_some());
        assert_eq!(body.as_deref(), Some("ok"));
    }

    #[tokio::test]
    async fn a_disabled_webhook_enqueues_nothing() {
        let pool = pool().await;

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.expect("tx");
        let event = enqueue_note_webhook(
            &mut tx,
            "create",
            "blinko.note.create",
            serde_json::json!({}),
        )
        .await
        .expect("enqueue");
        tx.commit().await.expect("commit");

        assert!(event.is_none());
        let deliveries: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM "webhook_deliveries""#)
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(deliveries, 0);
    }
}
