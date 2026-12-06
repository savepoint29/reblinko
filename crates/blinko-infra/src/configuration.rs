use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::configuration::{
        ADMIN_KEYS, ConfigurationRepository, PREFERENCE_KEYS, PUBLIC_KEYS,
    },
};
use serde_json::{Map, Value};
use sqlx::{PgPool, Row};

#[derive(Clone)]
pub struct PostgresConfigurationRepository {
    pool: PgPool,
}
impl PostgresConfigurationRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("configuration", error.to_string())
}
#[async_trait]
impl ConfigurationRepository for PostgresConfigurationRepository {
    async fn list_safe(&self, account_id: Option<i64>) -> AppResult<Map<String, Value>> {
        let keys: Vec<&str> = if account_id.is_some() {
            PUBLIC_KEYS
                .iter()
                .chain(PREFERENCE_KEYS)
                .chain(ADMIN_KEYS)
                .copied()
                .collect()
        } else {
            PUBLIC_KEYS.to_vec()
        };
        let rows = sqlx::query(r#"SELECT "key", "config", "userId" FROM "config" WHERE "key"=ANY($1) AND ("userId" IS NULL OR "userId"=0 OR "userId"::bigint=$2) ORDER BY CASE WHEN "userId" IS NULL OR "userId"=0 THEN 0 ELSE 1 END, "id""#)
            .bind(keys).bind(account_id).fetch_all(&self.pool).await.map_err(db_error)?;
        let mut values = Map::new();
        for row in rows {
            let key: String = row.get("key");
            let raw: Option<Value> = row.get("config");
            if let Some(value) = raw.and_then(|v| v.get("value").cloned()) {
                values.insert(key, value);
            }
        }
        Ok(values)
    }
    async fn registration_allowed(&self) -> AppResult<bool> {
        let value: Option<Value> = sqlx::query_scalar(r#"SELECT "config" FROM "config" WHERE "key"='isAllowRegister' AND ("userId" IS NULL OR "userId"=0) ORDER BY "id" DESC LIMIT 1"#).fetch_optional(&self.pool).await.map_err(db_error)?.flatten();
        Ok(value
            .and_then(|v| v.get("value").and_then(Value::as_bool))
            .unwrap_or(false))
    }
    async fn save(&self, owner: Option<i64>, key: &str, value: Value) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(0x503935434F4E46_i64)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let owner = owner
            .map(i32::try_from)
            .transpose()
            .map_err(|_| AppError::InvalidInput("invalid account id".into()))?;
        let ids: Vec<i32> = sqlx::query_scalar(r#"SELECT "id" FROM "config" WHERE "key"=$1 AND ("userId"=$2 OR ($2 IS NULL AND ("userId" IS NULL OR "userId"=0))) ORDER BY "id""#).bind(key).bind(owner).fetch_all(&mut *tx).await.map_err(db_error)?;
        let wrapper = serde_json::json!({"type":match &value { Value::Bool(_)=>"boolean", Value::Number(_)=>"number", Value::String(_)=>"string", _=>"object" },"value":value});
        if let Some(id) = ids.first() {
            sqlx::query(r#"UPDATE "config" SET "config"=$2 WHERE "id"=$1"#)
                .bind(id)
                .bind(&wrapper)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            sqlx::query(r#"DELETE FROM "config" WHERE "id"=ANY($1)"#)
                .bind(&ids[1..])
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        } else {
            sqlx::query(r#"INSERT INTO "config" ("key","config","userId") VALUES ($1,$2,$3)"#)
                .bind(key)
                .bind(wrapper)
                .bind(owner)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        tx.commit().await.map_err(db_error)
    }
}
