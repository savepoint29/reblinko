//! Configuration storage for the embedded engine.
//!
//! The `config` table has the same shape on both engines (`key`, `config`, `userId`), so
//! the shape of this port is the same. Two differences are deliberate:
//!
//! - **No advisory lock.** PostgreSQL takes one because several connections may write
//!   the same key concurrently. SQLite serialises writers with `BEGIN IMMEDIATE`, which
//!   is the same guarantee for the single-writer model this engine has.
//! - **No maintenance gate.** The PostgreSQL path consults the restore barrier; here the
//!   writer transaction is exclusive for the whole file, so a restore cannot overlap it
//!   in-process by construction.
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::configuration::{
        ADMIN_KEYS, ConfigurationRepository, PREFERENCE_KEYS, PUBLIC_KEYS,
    },
};
use serde_json::{Map, Value};
use sqlx::SqlitePool;

pub struct SqliteConfigurationRepository {
    pool: SqlitePool,
}

impl SqliteConfigurationRepository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("configuration", error.to_string())
}

#[async_trait]
impl ConfigurationRepository for SqliteConfigurationRepository {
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
        if keys.is_empty() {
            return Ok(Map::new());
        }
        // SQLite has no `= ANY($1)`, so the placeholder list is built from the key count.
        // The keys come from static arrays, never from input.
        let placeholders = vec!["?"; keys.len()].join(",");
        let sql = format!(
            r#"SELECT "key","config" FROM "config"
               WHERE "key" IN ({placeholders})
                 AND ("userId" IS NULL OR "userId"=0 OR "userId"=?)
               ORDER BY CASE WHEN "userId" IS NULL OR "userId"=0 THEN 0 ELSE 1 END, "id""#
        );
        let mut query = sqlx::query_as::<_, (String, Option<Value>)>(&sql);
        for key in &keys {
            query = query.bind(*key);
        }
        let rows = query
            .bind(account_id.unwrap_or(0))
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?;
        let mut values = Map::new();
        for (key, raw) in rows {
            if let Some(value) = raw.and_then(|v| v.get("value").cloned()) {
                values.insert(key, value);
            }
        }
        Ok(values)
    }

    async fn registration_allowed(&self) -> AppResult<bool> {
        let raw: Option<Option<Value>> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config"
               WHERE "key"='isAllowRegister' AND ("userId" IS NULL OR "userId"=0)
               ORDER BY "id" DESC LIMIT 1"#,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(raw
            .flatten()
            .and_then(|v| v.get("value").and_then(Value::as_bool))
            .unwrap_or(false))
    }

    async fn save(&self, owner: Option<i64>, key: &str, value: Value) -> AppResult<()> {
        let owner = owner
            .map(i32::try_from)
            .transpose()
            .map_err(|_| AppError::InvalidInput("invalid account id".into()))?;
        let wrapper = serde_json::json!({
            "type": match &value {
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                _ => "object",
            },
            "value": value
        });

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let ids: Vec<i64> = sqlx::query_scalar(
            r#"SELECT "id" FROM "config"
               WHERE "key"=?1 AND ("userId"=?2 OR (?2 IS NULL AND ("userId" IS NULL OR "userId"=0)))
               ORDER BY "id""#,
        )
        .bind(key)
        .bind(owner)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;

        if let Some(id) = ids.first() {
            sqlx::query(r#"UPDATE "config" SET "config"=?2 WHERE "id"=?1"#)
                .bind(id)
                .bind(&wrapper)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            // A previous deployment may have left duplicates for the same key and
            // owner; keep the first and drop the rest so reads stay deterministic.
            for duplicate in &ids[1..] {
                sqlx::query(r#"DELETE FROM "config" WHERE "id"=?1"#)
                    .bind(duplicate)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
            }
        } else {
            sqlx::query(r#"INSERT INTO "config" ("key","config","userId") VALUES (?1,?2,?3)"#)
                .bind(key)
                .bind(&wrapper)
                .bind(owner)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        tx.commit().await.map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::database::SqliteDatabase;

    async fn repo() -> (SqliteDatabase, SqliteConfigurationRepository) {
        let path = std::env::temp_dir().join(format!("blinko-cfg-{}.db", uuid::Uuid::new_v4()));
        let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
            .await
            .expect("opens");
        let repo = SqliteConfigurationRepository::new(database.pool().clone());
        (database, repo)
    }

    /// A saved value must come back through the safe projection, and a second save must
    /// update rather than duplicate it.
    #[tokio::test]
    async fn a_saved_value_is_read_back_and_updated_in_place() {
        let (database, repo) = repo().await;
        repo.save(None, "isAllowRegister", Value::Bool(true))
            .await
            .expect("saves");
        assert!(repo.registration_allowed().await.expect("reads"));

        repo.save(None, "isAllowRegister", Value::Bool(false))
            .await
            .expect("updates");
        assert!(!repo.registration_allowed().await.expect("reads"));

        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM config WHERE key='isAllowRegister'")
                .fetch_one(database.pool())
                .await
                .expect("counts");
        assert_eq!(rows, 1, "a second save must not add a duplicate row");
    }

    /// The safe projection must not leak keys outside the allowed sets.
    #[tokio::test]
    async fn list_safe_only_returns_allowed_keys() {
        let (database, repo) = repo().await;
        repo.save(None, "secretSomethingElse", Value::String("x".into()))
            .await
            .expect("saves");
        repo.save(None, "customTitle", Value::String("Blinko".into()))
            .await
            .expect("saves");

        let values = repo.list_safe(Some(1)).await.expect("lists");
        assert_eq!(
            values.get("customTitle"),
            Some(&Value::String("Blinko".into())),
            "an allowed key must be visible: {values:?}"
        );
        assert!(
            !values.contains_key("secretSomethingElse"),
            "a key outside the allowed sets must not be returned: {values:?}"
        );

        drop(database);
    }
}
