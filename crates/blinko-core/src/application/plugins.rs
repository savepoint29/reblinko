//! Application service and repository port for scoped per-account plugin documents (ADR 0035).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{
    AppError, AppResult, RequestContext,
    domain::plugin::{
        PluginDocument, PluginDocumentSummary, validate_doc_key, validate_document_content,
        validate_plugin_id,
    },
};

#[async_trait]
pub trait PluginDocumentRepository: Send + Sync {
    async fn list(
        &self,
        account_id: i64,
        plugin_id: Option<&str>,
    ) -> AppResult<Vec<PluginDocumentSummary>>;

    async fn get(
        &self,
        account_id: i64,
        plugin_id: &str,
        doc_key: &str,
    ) -> AppResult<Option<PluginDocument>>;

    async fn upsert(
        &self,
        account_id: i64,
        plugin_id: &str,
        doc_key: &str,
        content: &Value,
    ) -> AppResult<PluginDocument>;

    async fn delete(&self, account_id: i64, plugin_id: &str, doc_key: &str) -> AppResult<()>;

    async fn delete_plugin(&self, account_id: i64, plugin_id: &str) -> AppResult<()>;
}

#[derive(Clone)]
pub struct PluginService {
    repository: Arc<dyn PluginDocumentRepository>,
}

impl PluginService {
    #[must_use]
    pub fn new(repository: Arc<dyn PluginDocumentRepository>) -> Self {
        Self { repository }
    }

    fn require_account(ctx: &RequestContext) -> AppResult<i64> {
        ctx.actor
            .as_ref()
            .map(|actor| actor.account_id)
            .ok_or_else(|| AppError::Unauthorized("authentication required".into()))
    }

    pub async fn list(
        &self,
        ctx: &RequestContext,
        plugin_id: Option<&str>,
    ) -> AppResult<Vec<PluginDocumentSummary>> {
        let account_id = Self::require_account(ctx)?;
        let validated = match plugin_id {
            Some(id) => Some(validate_plugin_id(id)?),
            None => None,
        };
        self.repository.list(account_id, validated).await
    }

    pub async fn get(
        &self,
        ctx: &RequestContext,
        plugin_id: &str,
        doc_key: &str,
    ) -> AppResult<PluginDocument> {
        let account_id = Self::require_account(ctx)?;
        let plugin_id = validate_plugin_id(plugin_id)?;
        let doc_key = validate_doc_key(doc_key)?;
        self.repository
            .get(account_id, plugin_id, doc_key)
            .await?
            .ok_or_else(|| AppError::NotFound("plugin document not found".into()))
    }

    pub async fn upsert(
        &self,
        ctx: &RequestContext,
        plugin_id: &str,
        doc_key: &str,
        content: &Value,
    ) -> AppResult<PluginDocument> {
        let account_id = Self::require_account(ctx)?;
        let plugin_id = validate_plugin_id(plugin_id)?;
        let doc_key = validate_doc_key(doc_key)?;
        let _ = validate_document_content(content)?;
        self.repository
            .upsert(account_id, plugin_id, doc_key, content)
            .await
    }

    pub async fn delete(
        &self,
        ctx: &RequestContext,
        plugin_id: &str,
        doc_key: &str,
    ) -> AppResult<()> {
        let account_id = Self::require_account(ctx)?;
        let plugin_id = validate_plugin_id(plugin_id)?;
        let doc_key = validate_doc_key(doc_key)?;
        self.repository.delete(account_id, plugin_id, doc_key).await
    }

    pub async fn delete_plugin(&self, ctx: &RequestContext, plugin_id: &str) -> AppResult<()> {
        let account_id = Self::require_account(ctx)?;
        let plugin_id = validate_plugin_id(plugin_id)?;
        self.repository.delete_plugin(account_id, plugin_id).await
    }
}
