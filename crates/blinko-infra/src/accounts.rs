use crate::auth::PostgresAccountRepository;
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult, application::accounts::AccountDirectory, domain::account::Account,
    ports::auth::AccountRepository,
};
use sqlx::PgPool;
#[derive(Clone)]
pub struct PostgresAccountDirectory {
    pool: PgPool,
}
impl PostgresAccountDirectory {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("accounts", error.to_string())
}
#[async_trait]
impl AccountDirectory for PostgresAccountDirectory {
    async fn get(&self, id: i64) -> AppResult<Option<Account>> {
        PostgresAccountRepository::new(self.pool.clone())
            .find_by_id(id)
            .await
    }
    async fn list(&self) -> AppResult<Vec<Account>> {
        let ids: Vec<i32> = sqlx::query_scalar(r#"SELECT "id" FROM "accounts" ORDER BY "id""#)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let mut all = vec![];
        for id in ids {
            if let Some(a) = self.get(i64::from(id)).await? {
                all.push(a)
            }
        }
        Ok(all)
    }
    async fn register(&self, name: &str, password_hash: &str, admin: bool) -> AppResult<Account> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query(r#"LOCK TABLE "accounts" IN EXCLUSIVE MODE"#)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if !admin {
            let policy:Option<serde_json::Value>=sqlx::query_scalar(r#"SELECT "config" FROM "config" WHERE "key"='isAllowRegister' AND ("userId" IS NULL OR "userId"=0) ORDER BY "id" DESC LIMIT 1"#).fetch_optional(&mut *tx).await.map_err(db)?.flatten();
            if !policy
                .and_then(|v| v.get("value").and_then(serde_json::Value::as_bool))
                .unwrap_or(false)
            {
                return Err(AppError::Forbidden(
                    "registration is disabled; first administrator uses setup".into(),
                ));
            }
        }
        let exists: bool =
            sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "accounts" WHERE "name"=$1)"#)
                .bind(name)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if exists {
            return Err(AppError::InvalidInput("username already exists".into()));
        }
        let id:i32=sqlx::query_scalar(r#"INSERT INTO "accounts" ("name","nickname","password","role","loginType") VALUES ($1,$1,$2,'user','credentials') RETURNING "id""#).bind(name).bind(password_hash).fetch_one(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        self.get(i64::from(id))
            .await?
            .ok_or_else(|| AppError::Internal("created account unavailable".into()))
    }
    async fn update_profile(&self, id: i64, nickname: &str, image: &str) -> AppResult<()> {
        let guard = crate::maintenance::Maintenance::new(&self.pool)
            .shared()
            .await?;
        let n=sqlx::query(r#"UPDATE "accounts" SET "nickname"=$2,"image"=$3,"updatedAt"=now() WHERE "id"::bigint=$1"#).bind(id).bind(nickname).bind(image).execute(&self.pool).await.map_err(db)?.rows_affected();
        drop(guard);
        if n == 0 {
            return Err(AppError::NotFound("account not found".into()));
        }
        Ok(())
    }
    async fn update_password(&self, id: i64, expected_hash: &str, hash: &str) -> AppResult<()> {
        let guard = crate::maintenance::Maintenance::new(&self.pool)
            .shared()
            .await?;
        let changed=sqlx::query(r#"UPDATE "accounts" SET "password"=$2,"apiToken"='',"authVersion"="authVersion"+1,"updatedAt"=now() WHERE "id"::bigint=$1 AND "password"=$3"#).bind(id).bind(hash).bind(expected_hash).execute(&self.pool).await.map_err(db)?.rows_affected();
        if changed != 1 {
            return Err(AppError::Unauthorized(
                "credentials changed concurrently; sign in again".into(),
            ));
        }
        drop(guard);
        Ok(())
    }
    async fn delete(&self, id: i64) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query(r#"LOCK TABLE "accounts" IN EXCLUSIVE MODE"#)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let role: Option<String> =
            sqlx::query_scalar(r#"SELECT "role" FROM "accounts" WHERE "id"::bigint=$1"#)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        if role.as_deref() == Some("superadmin") {
            return Err(AppError::Forbidden(
                "administrator deletion is not supported".into(),
            ));
        }
        let has_notes: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM "notes" WHERE "accountId"::bigint=$1)"#,
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if has_notes {
            return Err(AppError::InvalidInput(
                "account still owns notes; export and remove them first".into(),
            ));
        }
        sqlx::query(r#"DELETE FROM "noteInternalShare" WHERE "accountId"::bigint=$1"#)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query(r#"DELETE FROM "config" WHERE "userId"::bigint=$1"#)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let n = sqlx::query(r#"DELETE FROM "accounts" WHERE "id"::bigint=$1"#)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
        if n == 0 {
            return Err(AppError::NotFound("account not found".into()));
        }
        tx.commit().await.map_err(db)
    }
}
