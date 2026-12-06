use blinko_core::ports::{auth::AccountRepository, setup::SetupRepository};
use blinko_infra::sqlite::{
    auth::{SqliteAccountRepository, SqliteSetupRepository},
    database::SqliteDatabase,
};
use uuid::Uuid;

/// Windows releases the SQLite file handle slightly after `pool.close()` returns, so a
/// single `remove_file` races the OS and fails with "the file is being used by another
/// process". Retrying keeps the cleanup honest: a real leak still fails the test, while
/// normal teardown latency does not.
fn remove_sqlite_file(path: &std::path::Path) {
    for _ in 0..40 {
        match std::fs::remove_file(path) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
    std::fs::remove_file(path).expect("sqlite file must be released after close");
}

#[tokio::test]
async fn managed_schema_reopens_and_rejects_tampering() {
    let path = std::env::temp_dir().join(format!("blinko-schema-{}.db", Uuid::new_v4()));
    let path_str = path.to_str().unwrap();
    let database = SqliteDatabase::open(path_str).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM _blinko_migrations")
        .fetch_one(database.pool())
        .await
        .unwrap();
    assert_eq!(count, blinko_infra::sqlite::schema::MIGRATIONS.len() as i64);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
            .fetch_one(database.pool())
            .await
            .unwrap(),
        1
    );
    database.pool().close().await;
    let database = SqliteDatabase::open(path_str).await.unwrap();
    sqlx::query("UPDATE _blinko_migrations SET checksum='tampered' WHERE version=1")
        .execute(database.pool())
        .await
        .unwrap();
    database.pool().close().await;
    assert!(SqliteDatabase::open(path_str).await.is_err());
    remove_sqlite_file(&path);
}

#[tokio::test]
async fn unmanaged_database_is_preserved_and_refused() {
    let path = std::env::temp_dir().join(format!("blinko-unmanaged-{}.db", Uuid::new_v4()));
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
    sqlx::query("CREATE TABLE valuable(value TEXT)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO valuable VALUES('keep')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(SqliteDatabase::open(path.to_str().unwrap()).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT value FROM valuable")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "keep"
    );
    pool.close().await;
    remove_sqlite_file(&path);
}

#[tokio::test]
async fn setup_is_atomic_and_two_factor_fails_closed() {
    let database = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    let setup = SqliteSetupRepository::new(database.pool().clone());
    let (a, b) = tokio::join!(
        setup.create_first_superadmin("one", "hash"),
        setup.create_first_superadmin("two", "hash")
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_ne!(a.is_some(), b.is_some());
    let account = a.or(b).unwrap();
    assert_eq!(account.role, "superadmin");
    assert_eq!(setup.account_count().await.unwrap(), 1);
    let accounts = SqliteAccountRepository::new(database.pool().clone());
    assert!(!accounts.requires_two_factor(account.id).await.unwrap());
    sqlx::query("INSERT INTO config(key,config,userId) VALUES('twoFactorEnabled','broken',?)")
        .bind(account.id)
        .execute(database.pool())
        .await
        .unwrap();
    assert!(accounts.requires_two_factor(account.id).await.unwrap());
    sqlx::query("UPDATE config SET config='{\"value\":false}' WHERE key='twoFactorEnabled'")
        .execute(database.pool())
        .await
        .unwrap();
    assert!(!accounts.requires_two_factor(account.id).await.unwrap());
    accounts
        .update_api_token(account.id, "test-token")
        .await
        .unwrap();
    assert_eq!(
        accounts
            .find_by_id(account.id)
            .await
            .unwrap()
            .unwrap()
            .api_token,
        "test-token"
    );
}

#[tokio::test]
async fn backend_assembly_exposes_auth_and_conversations() {
    use blinko_core::domain::conversations::ConversationMode;
    use blinko_infra::backend::Backend;
    let database = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    let repositories = Backend::Sqlite(database.pool().clone())
        .repositories()
        .await
        .unwrap();
    let account = repositories
        .setup
        .create_first_superadmin("admin", "hash")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        repositories
            .accounts
            .find_by_name("admin")
            .await
            .unwrap()
            .unwrap()
            .id,
        account.id
    );
    let conversation = repositories
        .conversations
        .create(account.id, ConversationMode::Chat, "hello".into())
        .await
        .unwrap();
    assert_eq!(
        repositories
            .conversations
            .get(account.id, conversation.id)
            .await
            .unwrap()
            .title,
        "hello"
    );
    assert!(
        repositories
            .conversations
            .get(account.id + 1, conversation.id)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn managed_assembly_reuses_the_writer_barrier() {
    let database = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    let first = database.repositories().await.unwrap();
    let second = database.clone().repositories().await.unwrap();
    let exclusive = database.barrier().enter_exclusive().await.unwrap();
    assert!(first.barrier.is_paused().await.unwrap());
    assert!(second.barrier.enter_shared().await.unwrap().is_none());
    drop(exclusive);
    assert!(second.barrier.enter_shared().await.unwrap().is_some());
}

#[tokio::test]
async fn real_auth_service_login_revocation_and_two_factor() {
    use blinko_core::application::{auth::AuthService, setup::SetupService};
    use blinko_infra::auth::{LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier};
    use std::sync::Arc;
    let database = SqliteDatabase::open("sqlite::memory:").await.unwrap();
    let repositories = database.repositories().await.unwrap();
    let setup = SetupService::new(repositories.setup, Arc::new(LegacyPasswordHasher));
    let account = setup
        .initialize_first_admin("admin", "test-password")
        .await
        .unwrap();
    let auth = AuthService::new(
        repositories.accounts,
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new("isolated-test-secret")),
    );
    assert!(auth.login_session("admin", "wrong-password").await.is_err());
    let login = auth.login_session("admin", "test-password").await.unwrap();
    assert_eq!(
        auth.authenticate_token(&login.token).await.unwrap().id,
        account.id
    );
    sqlx::query("UPDATE accounts SET authVersion=authVersion+1 WHERE id=?")
        .bind(account.id)
        .execute(database.pool())
        .await
        .unwrap();
    assert!(auth.authenticate_token(&login.token).await.is_err());
    let api = auth
        .login_api_token("admin", "test-password")
        .await
        .unwrap();
    assert_eq!(
        auth.authenticate_token(&api.token).await.unwrap().id,
        account.id
    );
    sqlx::query(
        "INSERT INTO config(key,config,userId) VALUES('twoFactorEnabled','{\"value\":true}',?)",
    )
    .bind(account.id)
    .execute(database.pool())
    .await
    .unwrap();
    assert!(auth.login_session("admin", "test-password").await.is_err());
    assert!(auth.authenticate_token(&api.token).await.is_err());
}
