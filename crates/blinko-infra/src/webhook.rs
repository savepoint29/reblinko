use blinko_contract::jobs::{WebhookDeliveryJobPayload, webhook_delivery_job};
use blinko_core::{AppError, AppResult, domain::note::Note};
use serde_json::Value;
use sqlx::{FromRow, PgConnection, PgPool};
use url::Url;
use uuid::Uuid;

use crate::jobs::{EnqueueOptions, enqueue_job_with_options};

pub const WEBHOOK_PAYLOAD_VERSION: i32 = 1;
pub const WEBHOOK_MAX_ATTEMPTS: i32 = 5;
pub const WEBHOOK_RESPONSE_BODY_LIMIT: usize = 4096;

#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct WebhookConfig {
    pub endpoint: Option<String>,
    pub secret: Option<String>,
    pub enabled: bool,
}

impl WebhookConfig {
    #[must_use]
    pub fn has_secret(&self) -> bool {
        self.secret
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
    }
}

#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct WebhookDeliveryContext {
    pub endpoint: String,
    pub secret: String,
}

#[derive(Clone, Debug)]
pub struct DeliveryAttempt<'a> {
    pub status: &'a str,
    pub attempts: i32,
    pub status_code: Option<i32>,
    pub latency_ms: Option<i64>,
    pub response_body: Option<&'a str>,
    pub last_error: Option<&'a str>,
    pub delivered: bool,
}

pub async fn load_webhook_config(pool: &PgPool) -> AppResult<WebhookConfig> {
    sqlx::query_as::<_, WebhookConfig>(
        "SELECT endpoint, secret, enabled FROM webhook_config WHERE id = 1",
    )
    .fetch_one(pool)
    .await
    .map_err(db_error)
}

pub async fn update_webhook_config(
    pool: &PgPool,
    endpoint: Option<String>,
    secret: Option<String>,
    enabled: bool,
) -> AppResult<WebhookConfig> {
    let mut tx = pool.begin().await.map_err(db_error)?;
    let current = sqlx::query_as::<_, WebhookConfig>(
        "SELECT endpoint, secret, enabled FROM webhook_config WHERE id = 1 FOR UPDATE",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(db_error)?;

    let next_endpoint = endpoint.or(current.endpoint);
    let next_secret = secret.or(current.secret);

    if enabled {
        let endpoint = next_endpoint
            .as_deref()
            .ok_or_else(|| AppError::InvalidInput("webhook endpoint is required".to_owned()))?;
        validate_endpoint(endpoint)?;
        if next_secret
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        {
            return Err(AppError::InvalidInput(
                "webhook secret must not be empty when webhook is enabled".to_owned(),
            ));
        }
    } else if let Some(endpoint) = next_endpoint.as_deref()
        && !endpoint.trim().is_empty()
    {
        validate_endpoint(endpoint)?;
    }

    let updated = sqlx::query_as::<_, WebhookConfig>(
        r#"
        UPDATE webhook_config
        SET endpoint = $1, secret = $2, enabled = $3, updated_at = now()
        WHERE id = 1
        RETURNING endpoint, secret, enabled
        "#,
    )
    .bind(next_endpoint)
    .bind(next_secret)
    .bind(enabled)
    .fetch_one(&mut *tx)
    .await
    .map_err(db_error)?;

    tx.commit().await.map_err(db_error)?;
    Ok(updated)
}

pub async fn enqueue_note_webhook(
    connection: &mut PgConnection,
    webhook_type: &str,
    activity_type: &str,
    data: Value,
) -> AppResult<Option<Uuid>> {
    let config = sqlx::query_as::<_, WebhookConfig>(
        "SELECT endpoint, secret, enabled FROM webhook_config WHERE id = 1",
    )
    .fetch_one(&mut *connection)
    .await
    .map_err(db_error)?;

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
    sqlx::query(
        r#"
        INSERT INTO webhook_deliveries (
            event_id, webhook_type, activity_type, endpoint, signing_secret, status
        )
        VALUES ($1, $2, $3, $4, $5, 'pending')
        "#,
    )
    .bind(event_id)
    .bind(webhook_type)
    .bind(activity_type)
    .bind(endpoint)
    .bind(config.secret.as_deref())
    .execute(&mut *connection)
    .await
    .map_err(db_error)?;

    let payload = WebhookDeliveryJobPayload {
        event_id: event_id.to_string(),
        webhook_type: webhook_type.to_owned(),
        activity_type: activity_type.to_owned(),
        data,
    };
    let job = webhook_delivery_job(payload);
    let options = EnqueueOptions {
        payload_version: WEBHOOK_PAYLOAD_VERSION,
        max_attempts: WEBHOOK_MAX_ATTEMPTS,
        idempotency_key: Some(format!("webhook.delivery:{event_id}")),
    };
    let job_id = enqueue_job_with_options(connection, &job, &options).await?;

    sqlx::query(
        "UPDATE webhook_deliveries SET job_id = $2, updated_at = now() WHERE event_id = $1",
    )
    .bind(event_id)
    .bind(job_id)
    .execute(connection)
    .await
    .map_err(db_error)?;

    Ok(Some(event_id))
}

pub async fn load_delivery_context(
    pool: &PgPool,
    event_id: Uuid,
) -> AppResult<WebhookDeliveryContext> {
    sqlx::query_as::<_, WebhookDeliveryContext>(
        r#"
        SELECT d.endpoint, d.signing_secret AS secret
        FROM webhook_deliveries d
        WHERE d.event_id = $1
          AND d.signing_secret IS NOT NULL
          AND btrim(d.signing_secret) <> ''
        "#,
    )
    .bind(event_id)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?
    .ok_or_else(|| {
        AppError::InvalidInput("webhook delivery has no usable signing secret".to_owned())
    })
}

pub async fn record_delivery_attempt(
    pool: &PgPool,
    event_id: Uuid,
    attempt: DeliveryAttempt<'_>,
) -> AppResult<()> {
    let response_body = attempt.response_body.map(truncate_response_body);
    let result = sqlx::query(
        r#"
        UPDATE webhook_deliveries
        SET
            status = $2,
            attempts = $3,
            status_code = $4,
            latency_ms = $5,
            response_body = $6,
            last_error = $7,
            delivered_at = CASE WHEN $8 THEN now() ELSE delivered_at END,
            updated_at = now()
        WHERE event_id = $1
        "#,
    )
    .bind(event_id)
    .bind(attempt.status)
    .bind(attempt.attempts)
    .bind(attempt.status_code)
    .bind(attempt.latency_ms)
    .bind(response_body)
    .bind(attempt.last_error)
    .bind(attempt.delivered)
    .execute(pool)
    .await
    .map_err(db_error)?;

    if result.rows_affected() != 1 {
        return Err(AppError::NotFound(
            "webhook delivery event not found".to_owned(),
        ));
    }
    Ok(())
}

#[must_use]
pub fn truncate_response_body(body: &str) -> String {
    body.chars().take(WEBHOOK_RESPONSE_BODY_LIMIT).collect()
}

/// The note projection a webhook payload carries.
///
/// Shared by both engines so a subscriber sees the same field set and the same
/// timestamp format regardless of which database emitted the event. Times are
/// epoch milliseconds in both stores; the wire format is ISO-8601, which is what
/// the legacy webhook contract expects.
#[must_use]
pub(crate) fn note_webhook_data(note: &Note) -> Value {
    serde_json::json!({
        "id": note.id,
        "type": note.note_type,
        "content": &note.content,
        "isArchived": note.is_archived,
        "isRecycle": note.is_recycle,
        "isShare": note.is_share,
        "isTop": note.is_top,
        "isReviewed": note.is_reviewed,
        "sharePassword": &note.share_password,
        "shareEncryptedUrl": &note.share_encrypted_url,
        "shareExpiryDate": note.share_expiry_millis.map(format_iso8601_millis),
        "shareMaxView": note.share_max_view,
        "shareViewCount": note.share_view_count,
        "metadata": &note.metadata,
        "accountId": note.account_id,
        "sortOrder": note.sort_order,
        "createdAt": format_iso8601_millis(note.created_at_millis),
        "updatedAt": format_iso8601_millis(note.updated_at_millis),
    })
}

fn format_iso8601_millis(timestamp_ms: i64) -> String {
    const MILLIS_PER_DAY: i64 = 86_400_000;
    let days = timestamp_ms.div_euclid(MILLIS_PER_DAY);
    let day_millis = timestamp_ms.rem_euclid(MILLIS_PER_DAY);

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);

    let hour = day_millis / 3_600_000;
    let minute = (day_millis % 3_600_000) / 60_000;
    let second = (day_millis % 60_000) / 1_000;
    let millis = day_millis % 1_000;

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

pub(crate) fn validate_endpoint(endpoint: &str) -> AppResult<()> {
    let url = Url::parse(endpoint)
        .map_err(|error| AppError::InvalidInput(format!("invalid webhook endpoint: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AppError::InvalidInput(
            "webhook endpoint must use http or https".to_owned(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AppError::InvalidInput(
            "webhook endpoint must not contain embedded credentials".to_owned(),
        ));
    }
    if url.host_str().is_none() {
        return Err(AppError::InvalidInput(
            "webhook endpoint must include a host".to_owned(),
        ));
    }
    Ok(())
}

fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("postgres webhook", error.to_string())
}
