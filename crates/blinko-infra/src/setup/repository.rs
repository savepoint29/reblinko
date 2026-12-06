use async_trait::async_trait;
use blinko_core::{AppError, AppResult, domain::account::Account, ports::setup::SetupRepository};
use serde_json::json;
use sqlx::PgPool;

#[derive(Clone, Debug)]
pub struct PostgresSetupRepository {
    pool: PgPool,
}

impl PostgresSetupRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl SetupRepository for PostgresSetupRepository {
    async fn account_count(&self) -> AppResult<i64> {
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "accounts""#)
            .fetch_one(&self.pool)
            .await
            .map_err(db_error)
    }

    async fn create_first_superadmin(
        &self,
        name: &str,
        password_hash: &str,
    ) -> AppResult<Option<Account>> {
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        sqlx::query(r#"LOCK TABLE "accounts" IN EXCLUSIVE MODE"#)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

        let count: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "accounts""#)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        if count != 0 {
            tx.rollback().await.map_err(db_error)?;
            return Ok(None);
        }

        let id: i32 = sqlx::query_scalar(
            r#"
            INSERT INTO "accounts"
                ("name", "nickname", "password", "role", "loginType", "updatedAt")
            VALUES ($1, $1, $2, 'superadmin', '', now())
            RETURNING "id"
            "#,
        )
        .bind(name)
        .bind(password_hash)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;

        sqlx::query(
            r#"
            INSERT INTO "config" ("key", "config", "userId")
            VALUES ('theme', $1, $2)
            "#,
        )
        .bind(json!({ "value": "system" }))
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        tx.commit().await.map_err(db_error)?;

        Ok(Some(Account {
            id: i64::from(id),
            auth_version: 0,
            name: name.to_owned(),
            nickname: name.to_owned(),
            password_hash: password_hash.to_owned(),
            image: String::new(),
            api_token: String::new(),
            role: "superadmin".to_owned(),
            login_type: String::new(),
        }))
    }
}

fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("postgres setup", error.to_string())
}
