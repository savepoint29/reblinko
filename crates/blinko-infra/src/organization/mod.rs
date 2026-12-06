//! Durable, private suggestions; model output never authorizes a note mutation.
mod repository;
use blinko_core::{AppError, AppResult};
pub use repository::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub version: i64,
    pub automatic: bool,
    pub tags: bool,
    pub summary: bool,
    pub model_id: Option<Uuid>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            automatic: false,
            tags: true,
            summary: true,
            model_id: None,
        }
    }
}
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Suggestion {
    pub id: Uuid,
    pub version: i64,
    pub state: String,
    pub origin: String,
    pub result: Option<serde_json::Value>,
    pub model: Option<serde_json::Value>,
    pub error: Option<String>,
    pub created_at_millis: i64,
    pub tag_append_preview: Option<String>,
}
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Summary {
    pub content: String,
    pub stale: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct OrganizationView {
    pub suggestion: Option<Suggestion>,
    pub summary: Option<Summary>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApplyRequest {
    pub version: i64,
    pub tags: Vec<String>,
    pub summary: bool,
}
pub(crate) fn db(_: sqlx::Error) -> AppError {
    AppError::unavailable("AI organization", "storage operation failed")
}
pub(crate) fn conflict() -> AppError {
    AppError::Conflict("Suggestion or note changed. Reload and generate again.".into())
}

mod worker;
pub use worker::{OrganizationJobHandler, register};

pub(crate) mod request;

/// Organization storage, as either engine implements it.
///
/// The trait lives here rather than in `blinko-core` because its payload types
/// (`Settings`, `OrganizationView`, `ApplyRequest`) already live in this module; moving
/// them to core to host a port would have been a larger change than the port is worth.
/// When those types move, the trait moves with them.
#[async_trait::async_trait]
pub trait OrganizationStore: Send + Sync {
    async fn settings(&self, owner: i32) -> AppResult<Settings>;
    async fn save_settings(&self, owner: i32, settings: Settings) -> AppResult<Settings>;
    async fn generate(
        &self,
        owner: i32,
        note: i32,
        model: Option<Uuid>,
    ) -> AppResult<OrganizationView>;
    async fn get(&self, owner: i32, note: i32) -> AppResult<OrganizationView>;
    async fn reject(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        version: i64,
    ) -> AppResult<OrganizationView>;
    async fn apply(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        command: ApplyRequest,
    ) -> AppResult<OrganizationView>;
}

#[async_trait::async_trait]
impl OrganizationStore for Repository {
    async fn settings(&self, owner: i32) -> AppResult<Settings> {
        Repository::settings(self, owner).await
    }
    async fn save_settings(&self, owner: i32, settings: Settings) -> AppResult<Settings> {
        Repository::save_settings(self, owner, settings).await
    }
    async fn generate(
        &self,
        owner: i32,
        note: i32,
        model: Option<Uuid>,
    ) -> AppResult<OrganizationView> {
        Repository::generate(self, owner, note, model).await
    }
    async fn get(&self, owner: i32, note: i32) -> AppResult<OrganizationView> {
        Repository::get(self, owner, note).await
    }
    async fn reject(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        version: i64,
    ) -> AppResult<OrganizationView> {
        Repository::reject(self, owner, note, suggestion, version).await
    }
    async fn apply(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        command: ApplyRequest,
    ) -> AppResult<OrganizationView> {
        Repository::apply(self, owner, note, suggestion, command).await
    }
}

#[async_trait::async_trait]
impl OrganizationStore for crate::sqlite::organization::Repository {
    async fn settings(&self, owner: i32) -> AppResult<Settings> {
        crate::sqlite::organization::Repository::settings(self, owner).await
    }
    async fn save_settings(&self, owner: i32, settings: Settings) -> AppResult<Settings> {
        crate::sqlite::organization::Repository::save_settings(self, owner, settings).await
    }
    async fn generate(
        &self,
        owner: i32,
        note: i32,
        model: Option<Uuid>,
    ) -> AppResult<OrganizationView> {
        crate::sqlite::organization::Repository::generate(self, owner, note, model).await
    }
    async fn get(&self, owner: i32, note: i32) -> AppResult<OrganizationView> {
        crate::sqlite::organization::Repository::get(self, owner, note).await
    }
    async fn reject(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        version: i64,
    ) -> AppResult<OrganizationView> {
        crate::sqlite::organization::Repository::reject(self, owner, note, suggestion, version)
            .await
    }
    async fn apply(
        &self,
        owner: i32,
        note: i32,
        suggestion: Uuid,
        command: ApplyRequest,
    ) -> AppResult<OrganizationView> {
        crate::sqlite::organization::Repository::apply(self, owner, note, suggestion, command).await
    }
}
