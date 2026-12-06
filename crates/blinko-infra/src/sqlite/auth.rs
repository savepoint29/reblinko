//! SQLite accounts and atomic first-administrator setup.
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::account::Account,
    ports::{auth::AccountRepository, setup::SetupRepository},
};
use sqlx::{FromRow, SqlitePool};
pub const SCHEMA: &[&str] = &[
    r#"CREATE TABLE accounts(id INTEGER PRIMARY KEY AUTOINCREMENT, "authVersion" INTEGER NOT NULL DEFAULT 0, name TEXT NOT NULL UNIQUE, nickname TEXT NOT NULL DEFAULT '', password TEXT NOT NULL, image TEXT NOT NULL DEFAULT '', "apiToken" TEXT NOT NULL DEFAULT '', role TEXT NOT NULL DEFAULT 'user', "loginType" TEXT NOT NULL DEFAULT '', "createdAt" INTEGER NOT NULL DEFAULT (unixepoch()*1000), "updatedAt" INTEGER NOT NULL DEFAULT (unixepoch()*1000))"#,
    r#"CREATE TABLE config(id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, config TEXT NOT NULL, "userId" INTEGER REFERENCES accounts(id) ON DELETE CASCADE)"#,
    r#"CREATE UNIQUE INDEX config_global_key ON config(key) WHERE "userId" IS NULL"#,
    r#"CREATE UNIQUE INDEX config_user_key ON config(key,"userId") WHERE "userId" IS NOT NULL"#,
];
#[derive(Clone, Debug)]
pub struct SqliteAccountRepository {
    pool: SqlitePool,
}
impl SqliteAccountRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}
#[derive(FromRow)]
struct AccountRow {
    id: i64,
    auth_version: i64,
    name: String,
    nickname: String,
    password_hash: String,
    image: String,
    api_token: String,
    role: String,
    login_type: String,
}
impl From<AccountRow> for Account {
    fn from(r: AccountRow) -> Self {
        Self {
            id: r.id,
            auth_version: r.auth_version,
            name: r.name,
            nickname: r.nickname,
            password_hash: r.password_hash,
            image: r.image,
            api_token: r.api_token,
            role: r.role,
            login_type: r.login_type,
        }
    }
}
const SELECT: &str = r#"SELECT id,"authVersion" AS auth_version,name,nickname,password AS password_hash,image,"apiToken" AS api_token,role,"loginType" AS login_type FROM accounts"#;
fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite accounts", error.to_string())
}
#[async_trait]
impl AccountRepository for SqliteAccountRepository {
    async fn find_by_name(&self, name: &str) -> AppResult<Option<Account>> {
        sqlx::query_as::<_, AccountRow>(&format!("{SELECT} WHERE name=?"))
            .bind(name)
            .fetch_optional(&self.pool)
            .await
            .map(|r| r.map(Into::into))
            .map_err(db_error)
    }
    async fn find_by_id(&self, id: i64) -> AppResult<Option<Account>> {
        sqlx::query_as::<_, AccountRow>(&format!("{SELECT} WHERE id=?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map(|r| r.map(Into::into))
            .map_err(db_error)
    }
    async fn requires_two_factor(&self, id: i64) -> AppResult<bool> {
        let rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorEnabled' AND "userId"=?"#,
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;
        for row in rows {
            // Invalid security configuration must never admit an unverified session.
            match serde_json::from_str::<serde_json::Value>(&row)
                .ok()
                .and_then(|v| v.get("value").and_then(serde_json::Value::as_bool))
            {
                Some(false) => {}
                _ => return Ok(true),
            }
        }
        Ok(false)
    }
    async fn update_api_token(&self, id: i64, token: &str) -> AppResult<()> {
        let result = sqlx::query(r#"UPDATE accounts SET "apiToken"=?,"updatedAt"=? WHERE id=?"#)
            .bind(token)
            .bind(chrono::Utc::now().timestamp_millis())
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_error)?;
        if result.rows_affected() == 0 {
            return Err(AppError::NotFound("account not found".into()));
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct SqliteSetupRepository {
    pool: SqlitePool,
}
impl SqliteSetupRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}
#[async_trait]
impl SetupRepository for SqliteSetupRepository {
    async fn account_count(&self) -> AppResult<i64> {
        sqlx::query_scalar("SELECT count(*) FROM accounts")
            .fetch_one(&self.pool)
            .await
            .map_err(db_error)
    }
    async fn create_first_superadmin(
        &self,
        name: &str,
        password_hash: &str,
    ) -> AppResult<Option<Account>> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM accounts")
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        if count != 0 {
            tx.rollback().await.map_err(db_error)?;
            return Ok(None);
        }
        let now = chrono::Utc::now().timestamp_millis();
        let id:i64=sqlx::query_scalar(r#"INSERT INTO accounts(name,nickname,password,role,"createdAt","updatedAt") VALUES(?,?,?,'superadmin',?,?) RETURNING id"#).bind(name).bind(name).bind(password_hash).bind(now).bind(now).fetch_one(&mut *tx).await.map_err(db_error)?;
        sqlx::query(
            r#"INSERT INTO config(key,config,"userId") VALUES('theme','{"value":"system"}',?)"#,
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        let account = sqlx::query_as::<_, AccountRow>(&format!("{SELECT} WHERE id=?"))
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(Some(account.into()))
    }
}

/// Persisted signing key survives process restarts; competing initializers serialize.
pub async fn load_or_create_jwt_secret(pool: &SqlitePool) -> AppResult<String> {
    if let Ok(secret) = std::env::var("JWT_SECRET")
        && !secret.is_empty()
        && secret != "my_ultra_secure_nextauth_secret"
    {
        return Ok(secret);
    }
    persisted_jwt_secret(pool).await
}
async fn persisted_jwt_secret(pool: &SqlitePool) -> AppResult<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use rand::RngCore;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT config FROM config WHERE key='JWT_SECRET' AND \"userId\" IS NULL",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?;
    if let Some(stored) = stored {
        let value: serde_json::Value = serde_json::from_str(&stored)
            .map_err(|_| AppError::Configuration("Saved SQLite JWT secret is invalid".into()))?;
        let secret = value
            .get("value")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty() && *s != "my_ultra_secure_nextauth_secret")
            .ok_or_else(|| AppError::Configuration("Saved SQLite JWT secret is invalid".into()))?
            .to_owned();
        tx.commit().await.map_err(db_error)?;
        return Ok(secret);
    }
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let secret = STANDARD.encode(bytes);
    sqlx::query("INSERT INTO config(key,config) VALUES('JWT_SECRET',?)")
        .bind(serde_json::json!({"value":secret}).to_string())
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn persisted_secret_is_singleton_under_competing_startup() {
        let database = crate::sqlite::database::SqliteDatabase::open("sqlite::memory:")
            .await
            .unwrap();
        let (first, second) = tokio::join!(
            persisted_jwt_secret(database.pool()),
            persisted_jwt_secret(database.pool())
        );
        let first = first.unwrap();
        assert_eq!(first, second.unwrap());
        assert!(first.len() >= 43);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM config WHERE key='JWT_SECRET' AND userId IS NULL"
            )
            .fetch_one(database.pool())
            .await
            .unwrap(),
            1
        );
        assert_eq!(first, persisted_jwt_secret(database.pool()).await.unwrap());
    }
    #[tokio::test]
    async fn malformed_saved_secret_fails_closed_without_overwrite() {
        let database = crate::sqlite::database::SqliteDatabase::open("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("INSERT INTO config(key,config) VALUES('JWT_SECRET','{\"value\":\"\"}')")
            .execute(database.pool())
            .await
            .unwrap();
        assert!(persisted_jwt_secret(database.pool()).await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT config FROM config WHERE key='JWT_SECRET'")
                .fetch_one(database.pool())
                .await
                .unwrap(),
            "{\"value\":\"\"}"
        );
    }
}
