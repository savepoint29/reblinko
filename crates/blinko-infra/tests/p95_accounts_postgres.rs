use blinko_core::{
    RequestContext,
    application::{accounts::AccountService, auth::AuthService},
    ports::auth::AccountRepository,
};
use blinko_infra::{
    accounts::PostgresAccountDirectory,
    auth::{
        LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier,
        PostgresAccountRepository,
    },
    config::AppConfig,
    postgres::Database,
};
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires isolated PostgreSQL/pgvector"]
async fn registration_profile_password_and_tokens_are_secure() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let repo = Arc::new(PostgresAccountRepository::new(db.pool().clone()));
    let svc = AccountService::new(
        Arc::new(PostgresAccountDirectory::new(db.pool().clone())),
        Arc::new(LegacyPasswordHasher),
        Arc::new(LegacyPasswordVerifier),
    );
    assert!(svc.register("new-user", "old-password").await.is_err());
    sqlx::query(r#"INSERT INTO "config"("key","config","userId") VALUES('isAllowRegister','{"type":"boolean","value":true}',0)"#).execute(db.pool()).await.unwrap();
    let (a, b) = tokio::join!(
        svc.register("same-user", "old-password"),
        svc.register("same-user", "old-password")
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let user = a.or(b).unwrap();
    assert_eq!(user.role, "user");
    let ctx = RequestContext::authenticated(uuid::Uuid::nil(), user.id, "user");
    assert!(svc.create_user(&ctx, "no-admin", "password").await.is_err());
    assert!(
        svc.update_profile(&ctx, user.id + 1, "bad", "")
            .await
            .is_err()
    );
    svc.update_profile(&ctx, user.id, "中文昵称", "")
        .await
        .unwrap();
    assert_eq!(
        svc.detail(&ctx, user.id).await.unwrap().nickname,
        "中文昵称"
    );
    let auth = AuthService::new(
        repo.clone(),
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new("p95-local-test-secret")),
    );
    let session = auth
        .login_session("same-user", "old-password")
        .await
        .unwrap();
    let api = auth
        .login_api_token("same-user", "old-password")
        .await
        .unwrap();
    let legacy=jsonwebtoken::encode(&jsonwebtoken::Header::default(),&serde_json::json!({"sub":user.id.to_string(),"name":"same-user","role":"user","exp":4102444800u64}),&jsonwebtoken::EncodingKey::from_secret(b"p95-local-test-secret")).unwrap();
    repo.update_api_token(user.id, &legacy).await.unwrap();
    assert!(auth.authenticate_token(&legacy).await.is_ok());
    let rotated = auth.rotate_api_token(user.id).await.unwrap();
    assert!(
        auth.authenticate_token(&legacy).await.is_err(),
        "rotating migrated API token must revoke old versionless credential"
    );
    assert!(auth.authenticate_token(&api.token).await.is_err());
    assert!(auth.authenticate_token(&rotated).await.is_ok());
    let scoped = auth.issue_mcp_token(user.id).await.unwrap();
    assert!(auth.authenticate_token(&scoped).await.is_err());
    let (_, permissions) = auth
        .authenticate_token_with_permissions(&scoped)
        .await
        .unwrap();
    assert_eq!(permissions.unwrap(), vec!["notes.list", "notes.upsert"]);
    assert!(
        svc.reset_password(&ctx, user.id, "new-password")
            .await
            .is_err()
    );
    assert!(
        svc.update_password(&ctx, user.id, "wrong-password", "new-password")
            .await
            .is_err()
    );
    svc.update_password(&ctx, user.id, "old-password", "new-password")
        .await
        .unwrap();
    assert!(
        auth.authenticate_token(&session.token).await.is_err(),
        "password change must invalidate issued session"
    );
    assert!(
        auth.authenticate_token(&api.token).await.is_err(),
        "password change must invalidate API token"
    );
    assert!(
        auth.login_session("same-user", "old-password")
            .await
            .is_err()
    );
    let fresh = auth
        .login_session("same-user", "new-password")
        .await
        .unwrap();
    assert!(auth.authenticate_token(&fresh.token).await.is_ok());
    assert_eq!(
        repo.find_by_id(user.id).await.unwrap().unwrap().api_token,
        ""
    );
}
