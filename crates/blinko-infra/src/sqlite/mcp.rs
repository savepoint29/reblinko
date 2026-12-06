//! Remote MCP servers and their call audit on the embedded engine.
//!
//! The transport is untouched: `mcp::client::Session` speaks streamable HTTP and never
//! sees a database. Only storage differs, and only in three places:
//!
//! - **No `FOR UPDATE` on `accounts`.** PostgreSQL takes the account row to serialise
//!   two concurrent saves. SQLite serialises writers with `BEGIN IMMEDIATE`, so the
//!   lock is the transaction.
//! - **Timestamps are epoch milliseconds.** `created_at` in the audit response is a
//!   string in both engines; here it is rendered as RFC 3339.
//! - **The audit JSON is built in Rust.** `jsonb_build_object` has no counterpart, and
//!   the "stuck in running for three minutes" rule is a `CASE` in SQL there; here it is
//!   the same comparison applied while projecting rows.
//!
//! The legacy `mcpServers` import is deliberately absent: that table belongs to the
//! Node application, so an embedded database never has one and the trait answers
//! `false` instead of pretending to look.

use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use chrono::{SecondsFormat, TimeZone, Utc};
use serde_json::{Value, json};
use sqlx::{Row, Sqlite, SqlitePool};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::mcp::store::{McpServerStore, Server, unavailable, validate};

/// A call left `running` for longer than this is reported as failed.
///
/// Three minutes is longer than the router's own 60s call timeout and 120s run
/// timeout, so a row still running past it belongs to a process that died mid-call.
const STALE_RUNNING_MILLIS: i64 = 180_000;

fn db(error: sqlx::Error) -> AppError {
    // The message is the same one PostgreSQL emits: the route turns it into a 503 and
    // the driver text would leak SQL into a user-facing response.
    let _ = error;
    unavailable()
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

fn timestamp(value: i64) -> String {
    Utc.timestamp_millis_opt(value).single().map_or_else(
        || value.to_string(),
        |t| t.to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

#[derive(Clone)]
pub struct Repository {
    pub pool: SqlitePool,
}

impl Repository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn server_row(row: &sqlx::sqlite::SqliteRow) -> AppResult<Server> {
    Ok(Server {
        id: row.try_get("id").map_err(db)?,
        owner_id: row.try_get("owner_id").map_err(db)?,
        name: row.try_get("name").map_err(db)?,
        url: row.try_get("url").map_err(db)?,
        token: row.try_get("token").map_err(db)?,
        enabled: row.try_get("enabled").map_err(db)?,
        revision: row.try_get("revision").map_err(db)?,
    })
}

const COLUMNS: &str = r#""id","owner_id","name","url","token","enabled","revision""#;

#[async_trait]
impl McpServerStore for Repository {
    async fn list(&self, owner: i64) -> AppResult<Vec<Server>> {
        let rows = sqlx::query(&format!(
            r#"SELECT {COLUMNS} FROM "remote_mcp_servers" WHERE "owner_id"=? ORDER BY "id" DESC"#
        ))
        .bind(owner)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter().map(server_row).collect()
    }

    async fn find(&self, owner: i64, id: i64) -> AppResult<Server> {
        let row = sqlx::query(&format!(
            r#"SELECT {COLUMNS} FROM "remote_mcp_servers" WHERE "owner_id"=? AND "id"=?"#
        ))
        .bind(owner)
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::NotFound("MCP server not found".into()))?;
        server_row(&row)
    }

    async fn save(
        &self,
        owner: i64,
        id: Option<i64>,
        name: String,
        url: String,
        token: Option<String>,
        enabled: bool,
    ) -> AppResult<Server> {
        validate(&name, token.as_ref())?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let row = match id {
            Some(id) => sqlx::query(&format!(
                r#"UPDATE "remote_mcp_servers"
                      SET "name"=?3,"url"=?4,"token"=COALESCE(?5,"token"),"enabled"=?6,
                          "revision"="revision"+1,"updated_at"=?7
                    WHERE "owner_id"=?1 AND "id"=?2
                RETURNING {COLUMNS}"#
            ))
            .bind(owner)
            .bind(id)
            .bind(&name)
            .bind(&url)
            .bind(&token)
            .bind(enabled)
            .bind(now_millis())
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
            .ok_or_else(|| AppError::NotFound("MCP server not found".into()))?,
            None => {
                let count: i64 = sqlx::query_scalar::<Sqlite, i64>(
                    r#"SELECT count(*) FROM "remote_mcp_servers" WHERE "owner_id"=?"#,
                )
                .bind(owner)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
                if count >= 16 {
                    return Err(AppError::InvalidInput("server limit reached".into()));
                }
                sqlx::query(&format!(
                    r#"INSERT INTO "remote_mcp_servers"
                         ("owner_id","name","url","token","enabled","created_at","updated_at")
                       VALUES(?1,?2,?3,?4,?5,?6,?6)
                       RETURNING {COLUMNS}"#
                ))
                .bind(owner)
                .bind(&name)
                .bind(&url)
                .bind(token.unwrap_or_default())
                .bind(enabled)
                .bind(now_millis())
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?
            }
        };
        tx.commit().await.map_err(db)?;
        server_row(&row)
    }

    async fn delete(&self, owner: i64, id: i64) -> AppResult<()> {
        let result =
            sqlx::query(r#"DELETE FROM "remote_mcp_servers" WHERE "owner_id"=? AND "id"=?"#)
                .bind(owner)
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(db)?;
        if result.rows_affected() == 0 {
            return Err(AppError::NotFound("MCP server not found".into()));
        }
        Ok(())
    }

    async fn audit_start(
        &self,
        id: Uuid,
        owner: i64,
        server: i64,
        tool: Option<&str>,
        kind: &str,
    ) -> AppResult<()> {
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "mcp_call_audit"("id","owner_id","server_id","tool_name","kind","status")
               VALUES(?,?,?,?,?,'running')"#,
        )
        .bind(id.to_string())
        .bind(owner)
        .bind(server)
        .bind(tool)
        .bind(kind)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn audit_finish(
        &self,
        id: Uuid,
        owner: i64,
        status: &str,
        error: Option<&str>,
    ) -> AppResult<()> {
        // Scoped by owner as well as id: a run id is a client-supplied UUID, and an
        // update that only matched the id would let one account finish another's row.
        sqlx::query::<Sqlite>(
            r#"UPDATE "mcp_call_audit" SET "status"=?3,"error_code"=?4,"updated_at"=?5
                WHERE "id"=?1 AND "owner_id"=?2"#,
        )
        .bind(id.to_string())
        .bind(owner)
        .bind(status)
        .bind(error)
        .bind(now_millis())
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn audit(&self, owner: i64) -> AppResult<Vec<Value>> {
        let rows = sqlx::query::<Sqlite>(
            r#"SELECT "id","server_id","tool_name","kind","status","error_code","created_at"
                 FROM "mcp_call_audit" WHERE "owner_id"=?
                ORDER BY "created_at" DESC LIMIT 50"#,
        )
        .bind(owner)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        let cutoff = now_millis() - STALE_RUNNING_MILLIS;
        rows.iter()
            .map(|row| {
                let status: String = row.try_get("status").map_err(db)?;
                let created_at: i64 = row.try_get("created_at").map_err(db)?;
                let error_code: Option<String> = row.try_get("error_code").map_err(db)?;
                let stale = status == "running" && created_at < cutoff;
                Ok(json!({
                    "id": row.try_get::<String, _>("id").map_err(db)?,
                    "server_id": row.try_get::<Option<i64>, _>("server_id").map_err(db)?,
                    "tool_name": row.try_get::<Option<String>, _>("tool_name").map_err(db)?,
                    "kind": row.try_get::<String, _>("kind").map_err(db)?,
                    "status": if stale { "failed" } else { status.as_str() },
                    "error_code": if stale {
                        Some("remote_outcome_unknown_after_disconnect".to_owned())
                    } else {
                        error_code
                    },
                    "created_at": timestamp(created_at),
                }))
            })
            .collect()
    }

    async fn legacy_importable(&self) -> AppResult<bool> {
        Ok(false)
    }

    fn legacy_pool(&self) -> Option<&sqlx::PgPool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in crate::sqlite::auth::SCHEMA {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("the accounts table the owner column references applies");
        }
        // The identity stub comes first: migration 4 created it, and migration 15
        // extends it in place. A fixture that skipped it would test a schema no
        // deployment has.
        sqlx::query::<Sqlite>(crate::sqlite::schema::MCP_IDENTITY_TABLE)
            .execute(&pool)
            .await
            .expect("identity stub applies");
        for statement in crate::sqlite::schema::MCP_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "accounts"("id","name","password") VALUES(1,'owner','x')"#,
        )
        .execute(&pool)
        .await
        .expect("owner account");
        pool
    }

    async fn save(repository: &Repository, id: Option<i64>, name: &str) -> AppResult<Server> {
        repository
            .save(
                1,
                id,
                name.into(),
                "https://mcp.example.test/mcp".into(),
                Some("token".into()),
                true,
            )
            .await
    }

    #[tokio::test]
    async fn save_creates_then_updates_and_bumps_the_revision() {
        let pool = pool().await;
        let repository = Repository::new(pool);
        let created = save(&repository, None, "primary").await.expect("create");
        assert_eq!(created.revision, 1);
        assert_eq!(created.owner_id, 1);
        assert!(created.enabled);

        let updated = repository
            .save(
                1,
                Some(created.id),
                "renamed".into(),
                "https://mcp.example.test/mcp".into(),
                None,
                false,
            )
            .await
            .expect("update");
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.name, "renamed");
        assert_eq!(
            updated.token, "token",
            "omitting the token keeps the stored one"
        );
        assert_eq!(updated.revision, 2);
        assert!(!updated.enabled);
    }

    #[tokio::test]
    async fn another_owner_cannot_touch_a_server() {
        let pool = pool().await;
        let repository = Repository::new(pool);
        let created = save(&repository, None, "primary").await.expect("create");
        assert!(repository.find(2, created.id).await.is_err());
        assert!(
            repository
                .save(
                    2,
                    Some(created.id),
                    "x".into(),
                    "https://mcp.example.test/mcp".into(),
                    None,
                    true
                )
                .await
                .is_err()
        );
        assert!(repository.delete(2, created.id).await.is_err());
        assert!(repository.find(1, created.id).await.is_ok());
    }

    #[tokio::test]
    async fn the_server_limit_is_enforced() {
        let pool = pool().await;
        let repository = Repository::new(pool);
        for index in 0..16 {
            save(&repository, None, &format!("server-{index}"))
                .await
                .expect("under the limit");
        }
        let error = match save(&repository, None, "one-too-many").await {
            Ok(_) => panic!("seventeen servers must be refused"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("server limit reached"));
    }

    #[tokio::test]
    async fn invalid_configuration_is_refused() {
        let pool = pool().await;
        let repository = Repository::new(pool);
        assert!(save(&repository, None, "   ").await.is_err());
        assert!(save(&repository, None, "control\u{7}").await.is_err());
    }

    /// A row written before a call and never finished is a crash, not a success: the
    /// audit must say the outcome is unknown rather than leave `running` forever.
    #[tokio::test]
    async fn a_stale_running_entry_is_reported_as_a_failed_call() {
        let pool = pool().await;
        let repository = Repository::new(pool.clone());
        let created = save(&repository, None, "primary").await.expect("create");
        let run = Uuid::new_v4();
        repository
            .audit_start(run, 1, created.id, Some("echo"), "call")
            .await
            .expect("start");
        sqlx::query::<Sqlite>(r#"UPDATE "mcp_call_audit" SET "created_at"=? WHERE "id"=?"#)
            .bind(now_millis() - 600_000)
            .bind(run.to_string())
            .execute(&pool)
            .await
            .expect("age the row");

        let entries = repository.audit(1).await.expect("audit");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["status"], json!("failed"));
        assert_eq!(
            entries[0]["error_code"],
            json!("remote_outcome_unknown_after_disconnect")
        );
        assert_eq!(entries[0]["tool_name"], json!("echo"));
    }

    #[tokio::test]
    async fn a_finished_call_keeps_its_status() {
        let pool = pool().await;
        let repository = Repository::new(pool);
        let created = save(&repository, None, "primary").await.expect("create");
        let run = Uuid::new_v4();
        repository
            .audit_start(run, 1, created.id, None, "run")
            .await
            .expect("start");
        repository
            .audit_finish(run, 1, "succeeded", None)
            .await
            .expect("finish");
        let entries = repository.audit(1).await.expect("audit");
        assert_eq!(entries[0]["status"], json!("succeeded"));
        assert_eq!(entries[0]["kind"], json!("run"));
        assert_eq!(entries[0]["error_code"], json!(null));

        // Another account cannot finish this owner's row.
        repository
            .audit_finish(run, 2, "failed", Some("hijack"))
            .await
            .expect("scoped update matches nothing");
        let entries = repository.audit(1).await.expect("audit");
        assert_eq!(entries[0]["status"], json!("succeeded"));
    }
}
