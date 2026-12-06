use blinko_core::{RequestContext, application::configuration::ConfigurationService};
use blinko_infra::{
    config::AppConfig, configuration::PostgresConfigurationRepository, postgres::Database,
};
use serde_json::json;
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL/pgvector"]
async fn configuration_scope_persistence_and_secret_preservation() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    sqlx::query(r#"INSERT INTO "accounts"("name","password","role") VALUES('admin','fixture','superadmin'),('user','fixture','user')"#).execute(db.pool()).await.unwrap();
    let ids: Vec<i32> = sqlx::query_scalar(r#"SELECT "id" FROM "accounts" ORDER BY "id""#)
        .fetch_all(db.pool())
        .await
        .unwrap();
    let admin = RequestContext::authenticated(uuid::Uuid::nil(), ids[0].into(), "superadmin");
    let user = RequestContext::authenticated(uuid::Uuid::nil(), ids[1].into(), "user");
    let anon = RequestContext::anonymous(uuid::Uuid::nil());
    sqlx::query(r#"INSERT INTO "config"("key","config","userId") VALUES('twoFactorSecret','{"value":"must-preserve"}',0),('theme','{"value":"light"}',0),('theme','{"value":"dark"}',0)"#).execute(db.pool()).await.unwrap();
    let make = || {
        ConfigurationService::new(Arc::new(PostgresConfigurationRepository::new(
            db.pool().clone(),
        )))
    };
    let s = make();
    assert!(!s.list(&anon).await.unwrap().contains_key("twoFactorSecret"));
    assert!(
        !s.list(&admin)
            .await
            .unwrap()
            .contains_key("twoFactorSecret")
    );
    assert!(
        s.update(&user, "isAllowRegister", json!(true))
            .await
            .is_err()
    );
    assert!(
        s.update(&user, "twoFactorSecret", json!("erase"))
            .await
            .is_err()
    );
    s.update(&admin, "isAllowRegister", json!(true))
        .await
        .unwrap();
    assert!(make().registration_allowed().await.unwrap());
    let (a, b) = tokio::join!(
        s.update(&user, "theme", json!("light")),
        s.update(&user, "theme", json!("dark"))
    );
    a.unwrap();
    b.unwrap();
    let count: i64 =
        sqlx::query_scalar(r#"SELECT count(*) FROM "config" WHERE "key"='theme' AND "userId"=$1"#)
            .bind(ids[1])
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(count, 1);
    s.update(&user, "toolbarVisibility", json!("always-hide-toolbar"))
        .await
        .unwrap();
    s.update(&user, "maxHomePageWidth", json!(0)).await.unwrap();
    assert_eq!(
        make().list(&user).await.unwrap()["toolbarVisibility"],
        json!("always-hide-toolbar")
    );
    assert_eq!(make().list(&anon).await.unwrap()["theme"], json!("dark"));
    let secret: serde_json::Value =
        sqlx::query_scalar(r#"SELECT "config" FROM "config" WHERE "key"='twoFactorSecret'"#)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(secret["value"], "must-preserve");
}
