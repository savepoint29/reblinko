use std::sync::Arc;

use blinko_core::{application::auth::AuthService, ports::auth::AccountRepository};
use blinko_infra::{
    auth::{
        LegacyJwtTokenService, LegacyPasswordVerifier, PostgresAccountRepository,
        load_or_create_jwt_secret,
    },
    config::AppConfig,
    postgres::Database,
};

const PASSWORD: &str = "blinko-rust-p0";
const ENCODED: &str = "pbkdf2:00112233445566778899aabbccddeeff:88a81166e02b4a9bb3c1b0c9b79a0a54451137629aad9356f4ce96660d1d4aa5713aa2edf657ca99267c91be9345949f6aa35176c50e50d74ca28909b5b1cd2c";

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn frozen_password_login_and_api_token_persistence_work() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    sqlx::query(r#"DELETE FROM "accounts" WHERE "name" = $1"#)
        .bind("p2-auth-user")
        .execute(database.pool())
        .await
        .expect("cleanup account");

    let id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO "accounts"
            ("name", "nickname", "password", "role", "updatedAt")
        VALUES ($1, $2, $3, $4, now())
        RETURNING "id"
        "#,
    )
    .bind("p2-auth-user")
    .bind("P2 Auth User")
    .bind(ENCODED)
    .bind("user")
    .fetch_one(database.pool())
    .await
    .expect("insert account");

    let secret = load_or_create_jwt_secret(database.pool())
        .await
        .expect("load JWT secret");
    let repository = Arc::new(PostgresAccountRepository::new(database.pool().clone()));
    let auth = AuthService::new(
        repository.clone(),
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new(secret)),
    );

    let session = auth
        .login_session("p2-auth-user", PASSWORD)
        .await
        .expect("session login");
    assert_eq!(session.account.id, i64::from(id));

    let authenticated = auth
        .authenticate_token(&session.token)
        .await
        .expect("authenticate session");
    assert_eq!(authenticated.id, i64::from(id));

    let api = auth
        .login_api_token("p2-auth-user", PASSWORD)
        .await
        .expect("api token login");

    let persisted = repository
        .find_by_id(i64::from(id))
        .await
        .expect("query account")
        .expect("account");
    assert_eq!(persisted.api_token, api.token);

    sqlx::query(r#"INSERT INTO "config" ("key", "config", "userId") VALUES ('twoFactorEnabled', '{"type":"boolean","value":true}', $1)"#)
        .bind(id).execute(database.pool()).await.expect("enable legacy 2FA");
    assert!(
        auth.login_session("p2-auth-user", PASSWORD).await.is_err(),
        "legacy 2FA cannot degrade to password only"
    );
    assert!(
        auth.login_api_token("p2-auth-user", PASSWORD)
            .await
            .is_err(),
        "API token login cannot bypass 2FA"
    );
    assert!(
        auth.authenticate_token(&session.token).await.is_err(),
        "preexisting session must be denied after enabling 2FA"
    );
    sqlx::query(r#"DELETE FROM "config" WHERE "key"='twoFactorEnabled' AND "userId"=$1"#)
        .bind(id)
        .execute(database.pool())
        .await
        .expect("cleanup 2FA config");

    sqlx::query(r#"DELETE FROM "accounts" WHERE "id" = $1"#)
        .bind(id)
        .execute(database.pool())
        .await
        .expect("cleanup account");
}
