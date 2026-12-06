use std::sync::Arc;

use blinko_core::{
    application::notes::NoteService,
    domain::note::{NewNote, NotePatch},
};
use blinko_infra::{
    config::AppConfig,
    notes::PostgresNoteRepository,
    postgres::Database,
    webhook::{load_webhook_config, update_webhook_config},
};
use serde_json::Value;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn p5_webhook_outbox_contract() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");
    cleanup(database.pool()).await;

    assert!(
        update_webhook_config(
            database.pool(),
            Some("https://example.invalid/hook".to_owned()),
            None,
            true,
        )
        .await
        .is_err(),
        "enabled webhook without secret must be rejected"
    );
    assert!(
        update_webhook_config(
            database.pool(),
            Some("ftp://example.invalid/hook".to_owned()),
            Some("secret".to_owned()),
            true,
        )
        .await
        .is_err(),
        "non-http endpoint must be rejected"
    );

    let config = update_webhook_config(
        database.pool(),
        Some("https://example.invalid/hook".to_owned()),
        Some("p5-secret".to_owned()),
        true,
    )
    .await
    .expect("enable webhook");
    assert!(config.enabled);
    assert!(config.has_secret());

    let owner_id = insert_account(database.pool(), "p5-webhook-owner").await;
    let service = NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    )));

    let created = service
        .create(
            owner_id,
            &NewNote {
                content: "created through p5 webhook outbox".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create note");
    let create = latest_delivery(database.pool(), "create").await;
    assert_eq!(create.activity_type, "blinko.note.create");
    assert_eq!(create.status, "pending");
    assert_eq!(create.job_kind, "webhook.delivery");
    assert_eq!(create.payload_version, 1);
    assert!(create.job_id > 0);
    assert_eq!(create.payload["webhook_type"], "create");
    assert_eq!(create.payload["activity_type"], "blinko.note.create");
    assert_eq!(create.payload["data"]["id"], created.id);
    assert_eq!(
        create.idempotency_key,
        format!("webhook.delivery:{}", create.event_id)
    );

    let updated = service
        .update(
            owner_id,
            created.id,
            &NotePatch {
                content: Some("updated through p5 webhook outbox".to_owned()),
                ..NotePatch::default()
            },
        )
        .await
        .expect("update note");
    let update = latest_delivery(database.pool(), "update").await;
    assert_eq!(update.activity_type, "blinko.note.update");
    assert_eq!(update.payload["data"]["id"], updated.id);
    assert_eq!(
        update.payload["data"]["content"],
        "updated through p5 webhook outbox"
    );

    service
        .delete(owner_id, created.id)
        .await
        .expect("delete note");
    let delete = latest_delivery(database.pool(), "delete").await;
    assert_eq!(delete.activity_type, "blinko.note.delete");
    assert_eq!(
        delete.payload["data"],
        serde_json::json!({ "ids": [created.id] })
    );

    update_webhook_config(database.pool(), None, None, false)
        .await
        .expect("disable webhook");
    let before = delivery_count(database.pool()).await;
    service
        .create(
            owner_id,
            &NewNote {
                content: "webhook disabled".to_owned(),
                ..NewNote::default()
            },
        )
        .await
        .expect("create with webhook disabled");
    assert_eq!(delivery_count(database.pool()).await, before);

    let persisted = load_webhook_config(database.pool())
        .await
        .expect("load config");
    assert!(!persisted.enabled);
    assert!(persisted.has_secret());
}

#[derive(Debug, sqlx::FromRow)]
struct DeliveryJob {
    event_id: uuid::Uuid,
    job_id: i64,
    activity_type: String,
    status: String,
    job_kind: String,
    payload_version: i32,
    payload: Value,
    idempotency_key: String,
}

async fn latest_delivery(pool: &PgPool, webhook_type: &str) -> DeliveryJob {
    sqlx::query_as::<_, DeliveryJob>(
        r#"
        SELECT
            d.event_id,
            d.job_id,
            d.activity_type,
            d.status,
            j.kind AS job_kind,
            j.payload_version,
            j.payload,
            j.idempotency_key
        FROM webhook_deliveries d
        JOIN jobs j ON j.id = d.job_id
        WHERE d.webhook_type = $1
        ORDER BY d.created_at DESC
        LIMIT 1
        "#,
    )
    .bind(webhook_type)
    .fetch_one(pool)
    .await
    .expect("delivery row")
}

async fn delivery_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM webhook_deliveries")
        .fetch_one(pool)
        .await
        .expect("delivery count")
}

async fn insert_account(pool: &PgPool, name: &str) -> i64 {
    let id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO accounts (
            "name", "password", "role", "nickname", "image", "loginType"
        )
        VALUES ($1, 'hash', 'user', '', '', 'password')
        RETURNING "id"
        "#,
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("insert account");
    i64::from(id)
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
    sqlx::query(r#"DELETE FROM "accounts""#)
        .execute(pool)
        .await
        .expect("clear accounts");
}
