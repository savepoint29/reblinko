//! Which database a router talks to.
//!
//! Routers used to take a `PgPool` directly, which made "supports SQLite" impossible
//! to express. The handle is an explicit enum rather than a trait object or a
//! "try one, then the other" fallback: the two engines hand out different pool types,
//! and a silent fallback would let a deployment answer from the wrong engine without
//! anyone noticing. A router that has not been converted yet still takes its own pool
//! type, so partial conversion cannot masquerade as full support.
use blinko_core::{
    AppResult,
    domain::ai_catalog::AiCatalog,
    ports::{conversations::ConversationRepository, rag::RagRepository},
};
use blinko_infra::ai::catalog::SavedCatalog;
use sqlx::{PgPool, SqlitePool};
use std::sync::Arc;

#[derive(Clone)]
pub enum DatabaseHandle {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}

impl DatabaseHandle {
    #[must_use]
    pub fn postgres(&self) -> Option<&PgPool> {
        match self {
            Self::Postgres(pool) => Some(pool),
            Self::Sqlite(_) => None,
        }
    }

    #[must_use]
    pub fn sqlite(&self) -> Option<&SqlitePool> {
        match self {
            Self::Sqlite(pool) => Some(pool),
            Self::Postgres(_) => None,
        }
    }

    /// Name used in diagnostics so an operator can tell which engine answered.
    #[must_use]
    pub fn engine(&self) -> &'static str {
        match self {
            Self::Postgres(_) => "postgres",
            Self::Sqlite(_) => "sqlite",
        }
    }
}

impl DatabaseHandle {
    /// Builds the conversation repository for this engine.
    ///
    /// Construction lives here so routers never match on the engine themselves; a
    /// router that did would be one more place that can pick the wrong backend.
    #[must_use]
    pub fn conversation_repository(&self) -> Arc<dyn ConversationRepository> {
        match self {
            Self::Postgres(pool) => Arc::new(
                blinko_infra::conversations::PostgresConversationRepository::new(pool.clone()),
            ),
            Self::Sqlite(pool) => Arc::new(
                blinko_infra::sqlite::conversations::SqliteConversationRepository::new(
                    pool.clone(),
                ),
            ),
        }
    }
}

impl DatabaseHandle {
    /// Reads the model catalog from this engine.
    ///
    /// Several routers need the catalog (the catalog form, the provider form, run
    /// preparation). Keeping the dispatch in one place means a new caller cannot
    /// accidentally assume PostgreSQL.
    pub async fn load_catalog(&self) -> AppResult<SavedCatalog> {
        match self {
            Self::Postgres(pool) => blinko_infra::ai::catalog::load(pool).await,
            Self::Sqlite(pool) => blinko_infra::sqlite::catalog::load(pool).await,
        }
    }

    /// Stores a catalog snapshot, honouring the caller's expected revision.
    pub async fn save_catalog(
        &self,
        expected_revision: i64,
        definition: AiCatalog,
        keys: std::collections::HashMap<uuid::Uuid, Option<String>>,
    ) -> AppResult<SavedCatalog> {
        match self {
            Self::Postgres(pool) => {
                blinko_infra::ai::catalog::save_snapshot(pool, expected_revision, definition, keys)
                    .await
            }
            Self::Sqlite(pool) => {
                blinko_infra::sqlite::catalog::save_snapshot(
                    pool,
                    expected_revision,
                    definition,
                    keys,
                )
                .await
            }
        }
    }

    /// The catalog when one has been stored, used by run preparation.
    pub async fn load_catalog_optional(&self) -> AppResult<Option<SavedCatalog>> {
        match self {
            Self::Postgres(pool) => blinko_infra::ai::catalog::load_optional(pool).await,
            Self::Sqlite(pool) => blinko_infra::sqlite::catalog::load_optional(pool).await,
        }
    }

    /// Configuration storage for this engine.
    #[must_use]
    pub fn configuration_repository(
        &self,
    ) -> Arc<dyn blinko_core::application::configuration::ConfigurationRepository> {
        match self {
            Self::Postgres(pool) => Arc::new(
                blinko_infra::configuration::PostgresConfigurationRepository::new(pool.clone()),
            ),
            Self::Sqlite(pool) => Arc::new(
                blinko_infra::sqlite::configuration::SqliteConfigurationRepository::new(
                    pool.clone(),
                ),
            ),
        }
    }

    /// Job status for this engine.
    #[must_use]
    pub fn job_status_repository(
        &self,
    ) -> Arc<dyn blinko_core::ports::job_status::JobStatusRepository> {
        match self {
            Self::Postgres(pool) => Arc::new(blinko_infra::jobs::StatusRepository(pool.clone())),
            Self::Sqlite(pool) => Arc::new(
                blinko_infra::sqlite::job_status::SqliteStatusRepository(pool.clone()),
            ),
        }
    }

    /// Agent execution storage for this engine.
    #[must_use]
    pub fn agent_repository(&self) -> Arc<dyn blinko_core::ports::agent::AgentExecutionRepository> {
        match self {
            Self::Postgres(pool) => Arc::new(blinko_infra::agent::PostgresAgentRepository::new(
                pool.clone(),
            )),
            Self::Sqlite(pool) => Arc::new(
                blinko_infra::sqlite::agent::SqliteAgentRepository::new(pool.clone()),
            ),
        }
    }

    /// Agent note tools for this engine.
    #[must_use]
    pub fn agent_note_tools(&self) -> Arc<dyn blinko_core::ports::agent::AgentNoteToolRepository> {
        match self {
            Self::Postgres(pool) => Arc::new(blinko_infra::agent::PostgresAgentNoteTools::new(
                pool.clone(),
            )),
            Self::Sqlite(pool) => Arc::new(blinko_infra::sqlite::agent::SqliteAgentNoteTools::new(
                pool.clone(),
            )),
        }
    }

    /// Remote MCP tools for the *agent*, which the embedded engine does not build.
    ///
    /// This is narrower than it sounds: the MCP client surface (server management,
    /// discovery, direct calls and the audit) runs on both engines through
    /// `mcp::store::McpServerStore`. What is PostgreSQL-only is the agent tool catalog -
    /// the discovered definitions snapshotted into `ai_agent_tool_catalog` and replayed
    /// inside a run. `Option` rather than an empty implementation: an empty catalog
    /// would look like an owner with no servers configured, which is a different fact.
    #[must_use]
    pub fn agent_remote_tools(
        &self,
        policy: blinko_infra::mcp::client::Policy,
    ) -> Option<Arc<blinko_infra::agent::AgentRemoteTools>> {
        match self {
            Self::Postgres(pool) => Some(Arc::new(blinko_infra::agent::AgentRemoteTools::new(
                pool.clone(),
                policy,
            ))),
            Self::Sqlite(_) => None,
        }
    }

    /// Organization storage for this engine.
    #[must_use]
    pub fn organization_store(&self) -> Arc<dyn blinko_infra::organization::OrganizationStore> {
        match self {
            Self::Postgres(pool) => {
                Arc::new(blinko_infra::organization::Repository::new(pool.clone()))
            }
            Self::Sqlite(pool) => Arc::new(blinko_infra::sqlite::organization::Repository::new(
                pool.clone(),
            )),
        }
    }

    /// Vector search for this engine, used by note-scoped retrieval.
    #[must_use]
    pub fn rag_repository(&self) -> Arc<dyn RagRepository> {
        match self {
            Self::Postgres(pool) => {
                Arc::new(blinko_infra::rag::repository::PostgresRagRepository {
                    pool: pool.clone(),
                })
            }
            Self::Sqlite(pool) => Arc::new(blinko_infra::sqlite::rag::SqliteRagRepository::new(
                pool.clone(),
            )),
        }
    }

    /// Provider configuration as the legacy admin form sees it.
    pub async fn load_provider_config(
        &self,
    ) -> AppResult<blinko_infra::ai::config::ProviderConfig> {
        match self {
            Self::Postgres(pool) => blinko_infra::ai::config::load(pool).await,
            Self::Sqlite(pool) => blinko_infra::sqlite::catalog::load_legacy(pool).await,
        }
    }

    /// Webhook configuration for this engine.
    pub async fn load_webhook_config(&self) -> AppResult<blinko_infra::webhook::WebhookConfig> {
        match self {
            Self::Postgres(pool) => blinko_infra::webhook::load_webhook_config(pool).await,
            Self::Sqlite(pool) => blinko_infra::sqlite::webhook::load_webhook_config(pool).await,
        }
    }

    /// Replaces the supplied webhook fields, leaving the others untouched.
    pub async fn update_webhook_config(
        &self,
        endpoint: Option<String>,
        secret: Option<String>,
        enabled: bool,
    ) -> AppResult<blinko_infra::webhook::WebhookConfig> {
        match self {
            Self::Postgres(pool) => {
                blinko_infra::webhook::update_webhook_config(pool, endpoint, secret, enabled).await
            }
            Self::Sqlite(pool) => {
                blinko_infra::sqlite::webhook::update_webhook_config(
                    pool, endpoint, secret, enabled,
                )
                .await
            }
        }
    }

    /// The frozen destination and signing key of one delivery.
    pub async fn load_delivery_context(
        &self,
        event_id: uuid::Uuid,
    ) -> AppResult<blinko_infra::webhook::WebhookDeliveryContext> {
        match self {
            Self::Postgres(pool) => {
                blinko_infra::webhook::load_delivery_context(pool, event_id).await
            }
            Self::Sqlite(pool) => {
                blinko_infra::sqlite::webhook::load_delivery_context(pool, event_id).await
            }
        }
    }

    /// Records one delivery attempt; the caller owns the HTTP outcome.
    pub async fn record_delivery_attempt(
        &self,
        event_id: uuid::Uuid,
        attempt: blinko_infra::webhook::DeliveryAttempt<'_>,
    ) -> AppResult<()> {
        match self {
            Self::Postgres(pool) => {
                blinko_infra::webhook::record_delivery_attempt(pool, event_id, attempt).await
            }
            Self::Sqlite(pool) => {
                blinko_infra::sqlite::webhook::record_delivery_attempt(pool, event_id, attempt)
                    .await
            }
        }
    }
}

impl std::fmt::Debug for DatabaseHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("DatabaseHandle")
            .field(&self.engine())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn sqlite(
        label: &str,
    ) -> (
        blinko_infra::sqlite::database::SqliteDatabase,
        std::path::PathBuf,
    ) {
        let path =
            std::env::temp_dir().join(format!("blinko-handle-{label}-{}.db", uuid::Uuid::new_v4()));
        let database =
            blinko_infra::sqlite::database::SqliteDatabase::open(path.to_string_lossy().as_ref())
                .await
                .expect("managed sqlite opens");
        (database, path)
    }

    /// The factory must reach the SQLite repository, not fall back to PostgreSQL.
    #[tokio::test]
    async fn conversation_repository_works_on_sqlite() {
        let (database, path) = sqlite("conv").await;
        let handle = DatabaseHandle::Sqlite(database.pool().clone());
        let repository = handle.conversation_repository();
        let page = repository.list(1, None, 10).await.expect("lists on sqlite");
        assert_eq!(page.items.len(), 0);
        drop(database);
        let _ = std::fs::remove_file(&path);
    }

    /// The dispatch must reach the SQLite implementation, not fall back to a
    /// PostgreSQL pool that does not exist on this deployment.
    #[tokio::test]
    async fn webhook_config_round_trips_on_sqlite() {
        let (database, path) = sqlite("webhook").await;
        let handle = DatabaseHandle::Sqlite(database.pool().clone());

        let initial = handle.load_webhook_config().await.expect("config");
        assert_eq!(initial.endpoint, None);
        assert!(!initial.enabled);

        let updated = handle
            .update_webhook_config(
                Some("https://example.test/hook".to_owned()),
                Some("s3cret".to_owned()),
                true,
            )
            .await
            .expect("update");
        assert!(updated.enabled);
        assert!(updated.has_secret());
        assert_eq!(
            updated.endpoint.as_deref(),
            Some("https://example.test/hook")
        );

        drop(database);
        let _ = std::fs::remove_file(&path);
    }

    /// These messages reach the user from the query route, so both engines must say
    /// the same thing in the same order: disabled first, then "no index built".
    #[tokio::test]
    async fn rag_activation_fails_the_same_way_on_sqlite() {
        let (database, path) = sqlite("rag").await;
        sqlx::query::<sqlx::Sqlite>("INSERT INTO rag_settings(id,enabled) VALUES(1,0)")
            .execute(database.pool())
            .await
            .expect("seed settings");
        let disabled = blinko_infra::sqlite::rag::active(database.pool())
            .await
            .expect_err("disabled index must refuse");
        assert!(
            disabled.to_string().contains("embedding is disabled"),
            "got: {disabled}"
        );

        sqlx::query::<sqlx::Sqlite>("UPDATE rag_settings SET enabled=1 WHERE id=1")
            .execute(database.pool())
            .await
            .expect("enable settings");
        let missing = blinko_infra::sqlite::rag::active(database.pool())
            .await
            .expect_err("enabled without a generation must refuse");
        assert!(
            missing.to_string().contains("build an embedding index"),
            "got: {missing}"
        );

        drop(database);
        let _ = std::fs::remove_file(&path);
    }
}
