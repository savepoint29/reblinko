//! Private configuration storage and resolution. Public HTTP DTOs are projections.
pub(crate) mod legacy;
mod resolve;
mod storage;
use super::config::ProviderConfig;
use blinko_core::domain::ai_catalog::{AiCatalog, ModelSelection};
pub use resolve::{resolve, resolve_for_test};
use std::collections::HashMap;
pub use storage::{initialize, load, load_on, load_optional, save, save_snapshot};
pub(crate) use storage::{legacy_on, read_on, update_legacy_on};
use uuid::Uuid;
/// Deliberately neither Debug nor Serialize: keys cannot enter generic HTTP output.
pub struct SavedCatalog {
    pub definition: AiCatalog,
    pub(crate) legacy_draft_provider_id: Option<Uuid>,
    pub(crate) credentials: HashMap<Uuid, String>,
}
pub struct ResolvedModel {
    pub provider: ProviderConfig,
    pub selection: ModelSelection,
}

impl SavedCatalog {
    pub fn has_api_key(&self, id: Uuid) -> bool {
        self.credentials.get(&id).is_some_and(|key| !key.is_empty())
    }
}
