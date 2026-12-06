use async_trait::async_trait;
use blinko_core::{AppError, AppResult, domain::account::Account, ports::auth::AccountRepository};
use sqlx::{FromRow, PgPool};

#[derive(Clone, Debug)]
pub struct PostgresAccountRepository {
    pool: PgPool,
}

impl PostgresAccountRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, FromRow)]
struct AccountRow {
    id: i32,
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
    fn from(row: AccountRow) -> Self {
        Self {
            id: i64::from(row.id),
            auth_version: row.auth_version,
            name: row.name,
            nickname: row.nickname,
            password_hash: row.password_hash,
            image: row.image,
            api_token: row.api_token,
            role: row.role,
            login_type: row.login_type,
        }
    }
}

#[async_trait]
impl AccountRepository for PostgresAccountRepository {
    async fn find_by_name(&self, name: &str) -> AppResult<Option<Account>> {
        fetch_account(
            &self.pool,
            r#"
            SELECT
                "id",
                "authVersion" AS auth_version,
                "name",
                "nickname",
                "password" AS password_hash,
                "image",
                "apiToken" AS api_token,
                "role",
                "loginType" AS login_type
            FROM "accounts"
            WHERE "name" = $1
            ORDER BY "id"
            LIMIT 1
            "#,
            name,
        )
        .await
    }

    async fn find_by_id(&self, id: i64) -> AppResult<Option<Account>> {
        let id = i32::try_from(id).map_err(|_| {
            AppError::Internal("account id is outside PostgreSQL INTEGER range".to_owned())
        })?;

        sqlx::query_as::<_, AccountRow>(
            r#"
            SELECT
                "id",
                "authVersion" AS auth_version,
                "name",
                "nickname",
                "password" AS password_hash,
                "image",
                "apiToken" AS api_token,
                "role",
                "loginType" AS login_type
            FROM "accounts"
            WHERE "id" = $1
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map(|row| row.map(Into::into))
        .map_err(|error| AppError::unavailable("postgres accounts", error.to_string()))
    }

    async fn requires_two_factor(&self, id: i64) -> AppResult<bool> {
        let rows: Vec<Option<serde_json::Value>> = sqlx::query_scalar(r#"SELECT "config" FROM "config" WHERE "key"='twoFactorEnabled' AND "userId"::bigint=$1"#).bind(id).fetch_all(&self.pool).await.map_err(|error| AppError::unavailable("postgres account security", error.to_string()))?;
        Ok(rows
            .iter()
            .flatten()
            .any(|v| v.get("value").and_then(serde_json::Value::as_bool) == Some(true)))
    }

    async fn update_api_token(&self, id: i64, token: &str) -> AppResult<()> {
        let id = i32::try_from(id).map_err(|_| {
            AppError::Internal("account id is outside PostgreSQL INTEGER range".to_owned())
        })?;

        let result = sqlx::query(
            r#"
            UPDATE "accounts"
            SET "apiToken" = $2, "updatedAt" = now()
            WHERE "id" = $1
            "#,
        )
        .bind(id)
        .bind(token)
        .execute(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres accounts", error.to_string()))?;

        if result.rows_affected() == 0 {
            return Err(AppError::NotFound("account not found".to_owned()));
        }

        Ok(())
    }
}

async fn fetch_account(pool: &PgPool, query: &str, name: &str) -> AppResult<Option<Account>> {
    sqlx::query_as::<_, AccountRow>(query)
        .bind(name)
        .fetch_optional(pool)
        .await
        .map(|row| row.map(Into::into))
        .map_err(|error| AppError::unavailable("postgres accounts", error.to_string()))
}
