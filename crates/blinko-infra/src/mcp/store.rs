//! What the MCP client surface needs from a database.
//!
//! The transport, the policy and the tool loop are engine-agnostic: they speak
//! streamable HTTP and JSON. Only the four tables behind them differ, so the router
//! talks to this trait instead of a `PgPool` and each engine supplies its own SQL.

use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use serde_json::Value;
use uuid::Uuid;

pub use super::repository::Server;

#[async_trait]
pub trait McpServerStore: Send + Sync {
    async fn list(&self, owner: i64) -> AppResult<Vec<Server>>;
    async fn find(&self, owner: i64, id: i64) -> AppResult<Server>;
    async fn save(
        &self,
        owner: i64,
        id: Option<i64>,
        name: String,
        url: String,
        token: Option<String>,
        enabled: bool,
    ) -> AppResult<Server>;
    async fn delete(&self, owner: i64, id: i64) -> AppResult<()>;
    async fn audit_start(
        &self,
        id: Uuid,
        owner: i64,
        server: i64,
        tool: Option<&str>,
        kind: &str,
    ) -> AppResult<()>;
    async fn audit_finish(
        &self,
        id: Uuid,
        owner: i64,
        status: &str,
        error: Option<&str>,
    ) -> AppResult<()>;
    async fn audit(&self, owner: i64) -> AppResult<Vec<Value>>;
    /// Whether the pre-1.9 `mcpServers` table exists to import from.
    ///
    /// Only a deployment upgraded from the Node application has it; the embedded
    /// schema never did, so its answer is `false` rather than an error.
    async fn legacy_importable(&self) -> AppResult<bool>;

    /// The PostgreSQL pool, when there is one, and only for the legacy import.
    ///
    /// The pre-1.9 `mcpServers` table is a PostgreSQL artefact of the Node
    /// application; the import reads and writes it in one transaction, so it cannot be
    /// expressed through the portable methods above. Returning `None` is how the
    /// embedded engine says "there is nothing of that kind here" without the router
    /// having to know which engine it is talking to.
    fn legacy_pool(&self) -> Option<&sqlx::PgPool>;
}

/// Shared input validation, so both engines reject the same configurations.
pub fn validate(name: &str, token: Option<&String>) -> AppResult<()> {
    if name.trim().is_empty()
        || name.chars().count() > 100
        || name.chars().any(char::is_control)
        || token
            .as_ref()
            .is_some_and(|s| s.len() > 8192 || s.chars().any(char::is_control))
    {
        return Err(AppError::InvalidInput("invalid MCP configuration".into()));
    }
    Ok(())
}

/// The message both engines use for a storage failure, which the router shows as 503.
pub fn unavailable() -> AppError {
    AppError::unavailable("MCP configuration", "storage operation failed")
}
