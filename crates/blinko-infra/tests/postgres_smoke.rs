use blinko_contract::jobs::JobSpec;
use blinko_infra::{config::AppConfig, jobs::enqueue_job, postgres::Database};
use serde_json::json;

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn migrations_readiness_and_transactional_enqueue_work() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let config = AppConfig::for_test(database_url);

    let database = Database::connect(&config).await.expect("connect");
    database.migrate().await.expect("migrate");
    database.ready().await.expect("ready");

    let mut transaction = database.pool().begin().await.expect("begin transaction");
    let job = JobSpec::new("p1.smoke", json!({ "source": "postgres_smoke" }));
    let id = enqueue_job(&mut transaction, &job)
        .await
        .expect("enqueue job");

    assert!(id > 0);
    transaction.rollback().await.expect("rollback");
}
