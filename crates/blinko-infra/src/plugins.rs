//! PostgreSQL and SQLite repositories for scoped per-account plugin documents (ADR 0035).

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::plugins::PluginDocumentRepository,
    domain::plugin::{
        MAX_DOCS_PER_PLUGIN, PluginDocument, PluginDocumentSummary, validate_document_content,
    },
};
use serde_json::Value;
use sqlx::{FromRow, PgPool, SqlitePool};

fn now_millis() -> AppResult<i64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AppError::Internal("system clock before UNIX epoch".into()))?
        .as_millis();
    i64::try_from(millis).map_err(|_| AppError::Internal("timestamp overflow".into()))
}

#[derive(Clone)]
pub struct PostgresPluginDocumentRepository {
    pool: PgPool,
}

impl PostgresPluginDocumentRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    fn db(e: sqlx::Error) -> AppError {
        AppError::unavailable("postgres plugin documents", e.to_string())
    }

    fn pg_id(id: i64) -> AppResult<i32> {
        i32::try_from(id).map_err(|_| AppError::Internal("account id out of PG range".into()))
    }
}

#[derive(FromRow)]
struct SummaryRow {
    plugin_id: String,
    doc_key: String,
    updated_at: i64,
}

#[derive(FromRow)]
struct PgDocRow {
    plugin_id: String,
    doc_key: String,
    content: Value,
    updated_at: i64,
}

#[async_trait]
impl PluginDocumentRepository for PostgresPluginDocumentRepository {
    async fn list(
        &self,
        account_id: i64,
        plugin_id: Option<&str>,
    ) -> AppResult<Vec<PluginDocumentSummary>> {
        let id = Self::pg_id(account_id)?;
        let rows: Vec<SummaryRow> = match plugin_id {
            Some(pid) => sqlx::query_as(
                r#"
                    SELECT plugin_id, doc_key, updated_at
                    FROM plugin_documents
                    WHERE account_id = $1 AND plugin_id = $2
                    ORDER BY plugin_id ASC, doc_key ASC
                    "#,
            )
            .bind(id)
            .bind(pid)
            .fetch_all(&self.pool)
            .await
            .map_err(Self::db)?,
            None => sqlx::query_as(
                r#"
                    SELECT plugin_id, doc_key, updated_at
                    FROM plugin_documents
                    WHERE account_id = $1
                    ORDER BY plugin_id ASC, doc_key ASC
                    "#,
            )
            .bind(id)
            .fetch_all(&self.pool)
            .await
            .map_err(Self::db)?,
        };
        Ok(rows
            .into_iter()
            .map(|r| PluginDocumentSummary {
                plugin_id: r.plugin_id,
                doc_key: r.doc_key,
                updated_at_millis: r.updated_at,
            })
            .collect())
    }

    async fn get(
        &self,
        account_id: i64,
        plugin_id: &str,
        doc_key: &str,
    ) -> AppResult<Option<PluginDocument>> {
        let id = Self::pg_id(account_id)?;
        let row: Option<PgDocRow> = sqlx::query_as(
            r#"
            SELECT plugin_id, doc_key, content, updated_at
            FROM plugin_documents
            WHERE account_id = $1 AND plugin_id = $2 AND doc_key = $3
            "#,
        )
        .bind(id)
        .bind(plugin_id)
        .bind(doc_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(Self::db)?;
        Ok(row.map(|r| PluginDocument {
            plugin_id: r.plugin_id,
            doc_key: r.doc_key,
            content: r.content,
            updated_at_millis: r.updated_at,
        }))
    }

    async fn upsert(
        &self,
        account_id: i64,
        plugin_id: &str,
        doc_key: &str,
        content: &Value,
    ) -> AppResult<PluginDocument> {
        let _ = validate_document_content(content)?;
        let id = Self::pg_id(account_id)?;
        let now = now_millis()?;
        let mut tx = self.pool.begin().await.map_err(Self::db)?;

        let locked: Option<i32> =
            sqlx::query_scalar(r#"SELECT "id" FROM "accounts" WHERE "id" = $1 FOR UPDATE"#)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(Self::db)?;
        if locked.is_none() {
            return Err(AppError::NotFound("account not found".into()));
        }

        let exists: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM plugin_documents
                WHERE account_id = $1 AND plugin_id = $2 AND doc_key = $3
            )
            "#,
        )
        .bind(id)
        .bind(plugin_id)
        .bind(doc_key)
        .fetch_one(&mut *tx)
        .await
        .map_err(Self::db)?;

        if !exists {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM plugin_documents WHERE account_id = $1 AND plugin_id = $2",
            )
            .bind(id)
            .bind(plugin_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(Self::db)?;
            if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_DOCS_PER_PLUGIN {
                return Err(AppError::Conflict(format!(
                    "plugin document quota exceeded (max {MAX_DOCS_PER_PLUGIN} documents per plugin)"
                )));
            }
        }

        let row: PgDocRow = sqlx::query_as(
            r#"
            INSERT INTO plugin_documents (account_id, plugin_id, doc_key, content, updated_at)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (account_id, plugin_id, doc_key)
            DO UPDATE SET content = EXCLUDED.content, updated_at = EXCLUDED.updated_at
            RETURNING plugin_id, doc_key, content, updated_at
            "#,
        )
        .bind(id)
        .bind(plugin_id)
        .bind(doc_key)
        .bind(content)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .map_err(Self::db)?;
        tx.commit().await.map_err(Self::db)?;

        Ok(PluginDocument {
            plugin_id: row.plugin_id,
            doc_key: row.doc_key,
            content: row.content,
            updated_at_millis: row.updated_at,
        })
    }

    async fn delete(&self, account_id: i64, plugin_id: &str, doc_key: &str) -> AppResult<()> {
        let id = Self::pg_id(account_id)?;
        sqlx::query(
            "DELETE FROM plugin_documents WHERE account_id = $1 AND plugin_id = $2 AND doc_key = $3",
        )
        .bind(id)
        .bind(plugin_id)
        .bind(doc_key)
        .execute(&self.pool)
        .await
        .map_err(Self::db)?;
        Ok(())
    }

    async fn delete_plugin(&self, account_id: i64, plugin_id: &str) -> AppResult<()> {
        let id = Self::pg_id(account_id)?;
        sqlx::query("DELETE FROM plugin_documents WHERE account_id = $1 AND plugin_id = $2")
            .bind(id)
            .bind(plugin_id)
            .execute(&self.pool)
            .await
            .map_err(Self::db)?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct SqlitePluginDocumentRepository {
    pool: SqlitePool,
}

impl SqlitePluginDocumentRepository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    fn db(e: sqlx::Error) -> AppError {
        AppError::unavailable("sqlite plugin documents", e.to_string())
    }
}

#[derive(FromRow)]
struct SqliteDocRow {
    plugin_id: String,
    doc_key: String,
    content: String,
    updated_at: i64,
}

#[async_trait]
impl PluginDocumentRepository for SqlitePluginDocumentRepository {
    async fn list(
        &self,
        account_id: i64,
        plugin_id: Option<&str>,
    ) -> AppResult<Vec<PluginDocumentSummary>> {
        let rows: Vec<SummaryRow> = match plugin_id {
            Some(pid) => sqlx::query_as(
                r#"
                    SELECT plugin_id, doc_key, updated_at
                    FROM plugin_documents
                    WHERE account_id = ?1 AND plugin_id = ?2
                    ORDER BY plugin_id ASC, doc_key ASC
                    "#,
            )
            .bind(account_id)
            .bind(pid)
            .fetch_all(&self.pool)
            .await
            .map_err(Self::db)?,
            None => sqlx::query_as(
                r#"
                    SELECT plugin_id, doc_key, updated_at
                    FROM plugin_documents
                    WHERE account_id = ?1
                    ORDER BY plugin_id ASC, doc_key ASC
                    "#,
            )
            .bind(account_id)
            .fetch_all(&self.pool)
            .await
            .map_err(Self::db)?,
        };
        Ok(rows
            .into_iter()
            .map(|r| PluginDocumentSummary {
                plugin_id: r.plugin_id,
                doc_key: r.doc_key,
                updated_at_millis: r.updated_at,
            })
            .collect())
    }

    async fn get(
        &self,
        account_id: i64,
        plugin_id: &str,
        doc_key: &str,
    ) -> AppResult<Option<PluginDocument>> {
        let row: Option<SqliteDocRow> = sqlx::query_as(
            r#"
            SELECT plugin_id, doc_key, content, updated_at
            FROM plugin_documents
            WHERE account_id = ?1 AND plugin_id = ?2 AND doc_key = ?3
            "#,
        )
        .bind(account_id)
        .bind(plugin_id)
        .bind(doc_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(Self::db)?;
        match row {
            Some(r) => {
                let content: Value = serde_json::from_str(&r.content).map_err(|e| {
                    AppError::Internal(format!("corrupt plugin document JSON: {e}"))
                })?;
                Ok(Some(PluginDocument {
                    plugin_id: r.plugin_id,
                    doc_key: r.doc_key,
                    content,
                    updated_at_millis: r.updated_at,
                }))
            }
            None => Ok(None),
        }
    }

    async fn upsert(
        &self,
        account_id: i64,
        plugin_id: &str,
        doc_key: &str,
        content: &Value,
    ) -> AppResult<PluginDocument> {
        let serialized = validate_document_content(content)?;
        let now = now_millis()?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(Self::db)?;

        let existing_account: Option<i64> =
            sqlx::query_scalar("SELECT id FROM accounts WHERE id = ?1")
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(Self::db)?;
        if existing_account.is_none() {
            return Err(AppError::NotFound("account not found".into()));
        }

        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM plugin_documents WHERE account_id = ?1 AND plugin_id = ?2 AND doc_key = ?3",
        )
        .bind(account_id)
        .bind(plugin_id)
        .bind(doc_key)
        .fetch_one(&mut *tx)
        .await
        .map_err(Self::db)?;

        if exists == 0 {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM plugin_documents WHERE account_id = ?1 AND plugin_id = ?2",
            )
            .bind(account_id)
            .bind(plugin_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(Self::db)?;
            if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_DOCS_PER_PLUGIN {
                return Err(AppError::Conflict(format!(
                    "plugin document quota exceeded (max {MAX_DOCS_PER_PLUGIN} documents per plugin)"
                )));
            }
        }

        sqlx::query(
            r#"
            INSERT INTO plugin_documents (account_id, plugin_id, doc_key, content, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT (account_id, plugin_id, doc_key)
            DO UPDATE SET content = excluded.content, updated_at = excluded.updated_at
            "#,
        )
        .bind(account_id)
        .bind(plugin_id)
        .bind(doc_key)
        .bind(&serialized)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(Self::db)?;
        tx.commit().await.map_err(Self::db)?;

        Ok(PluginDocument {
            plugin_id: plugin_id.to_owned(),
            doc_key: doc_key.to_owned(),
            content: content.clone(),
            updated_at_millis: now,
        })
    }

    async fn delete(&self, account_id: i64, plugin_id: &str, doc_key: &str) -> AppResult<()> {
        sqlx::query(
            "DELETE FROM plugin_documents WHERE account_id = ?1 AND plugin_id = ?2 AND doc_key = ?3",
        )
        .bind(account_id)
        .bind(plugin_id)
        .bind(doc_key)
        .execute(&self.pool)
        .await
        .map_err(Self::db)?;
        Ok(())
    }

    async fn delete_plugin(&self, account_id: i64, plugin_id: &str) -> AppResult<()> {
        sqlx::query("DELETE FROM plugin_documents WHERE account_id = ?1 AND plugin_id = ?2")
            .bind(account_id)
            .bind(plugin_id)
            .execute(&self.pool)
            .await
            .map_err(Self::db)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::database::SqliteDatabase;
    use serde_json::json;

    #[tokio::test]
    async fn sqlite_plugin_documents_crud_isolation_and_quota() {
        let db = SqliteDatabase::open("sqlite::memory:").await.unwrap();
        let pool = db.pool();
        let alice: i64 = sqlx::query_scalar(
            r#"INSERT INTO accounts(name, nickname, password, role) VALUES('alice', 'Alice', 'pbkdf2:a:b', 'superadmin') RETURNING id"#,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let bob: i64 = sqlx::query_scalar(
            r#"INSERT INTO accounts(name, nickname, password, role) VALUES('bob', 'Bob', 'pbkdf2:c:d', 'user') RETURNING id"#,
        )
        .fetch_one(pool)
        .await
        .unwrap();

        let repo = SqlitePluginDocumentRepository::new(pool.clone());
        let saved = repo
            .upsert(alice, "blinko.word-stats", "settings", &json!({"wpm": 240}))
            .await
            .unwrap();
        assert_eq!(saved.content, json!({"wpm": 240}));

        // Isolated per account
        assert!(
            repo.get(bob, "blinko.word-stats", "settings")
                .await
                .unwrap()
                .is_none()
        );
        assert!(repo.list(bob, None).await.unwrap().is_empty());

        // Upsert updates existing key in place
        let updated = repo
            .upsert(alice, "blinko.word-stats", "settings", &json!({"wpm": 300}))
            .await
            .unwrap();
        assert_eq!(updated.content, json!({"wpm": 300}));
        assert_eq!(
            repo.list(alice, Some("blinko.word-stats"))
                .await
                .unwrap()
                .len(),
            1
        );

        // Quota enforced at MAX_DOCS_PER_PLUGIN, while updating existing key still works
        for i in 0..MAX_DOCS_PER_PLUGIN {
            repo.upsert(alice, "blinko.quota", &format!("k-{i}"), &json!({ "i": i }))
                .await
                .unwrap();
        }
        let err = repo
            .upsert(alice, "blinko.quota", "overflow", &json!({ "over": true }))
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)));
        repo.upsert(alice, "blinko.quota", "k-0", &json!({ "updated": true }))
            .await
            .unwrap();

        // Delete plugin clears all keys for that plugin only
        repo.delete_plugin(alice, "blinko.quota").await.unwrap();
        assert!(
            repo.list(alice, Some("blinko.quota"))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            repo.get(alice, "blinko.word-stats", "settings")
                .await
                .unwrap()
                .is_some()
        );
    }
}
