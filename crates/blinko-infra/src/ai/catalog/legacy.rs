//! The legacy single-provider view of the model catalog.
//!
//! The catalog is the source of truth; the P6 provider configuration is a projection
//! kept alive for the older admin form. That projection is pure logic over
//! `SavedCatalog`, with no SQL in it, so it lives here once and both engines call it.
//! Duplicating it per engine would let the two answer differently for the same catalog,
//! which is the one thing a compatibility projection must never do.
use super::SavedCatalog;
use super::storage::{budget, validate_saved};
use crate::ai::config::ProviderConfig;
use blinko_core::{AppResult, domain::ai_catalog::*};
use uuid::Uuid;

fn invalid() -> blinko_core::AppError {
    blinko_core::AppError::InvalidInput("invalid AI catalog".into())
}

/// Derives the legacy provider configuration from a saved catalog.
///
/// The selected chat model wins; failing that, a provably incomplete draft provider is
/// surfaced with `enabled: false`. When neither exists the answer is the default
/// configuration - deleted P6 state must never be revived by a read.
pub(crate) fn project(c: &SavedCatalog) -> AppResult<ProviderConfig> {
    if let Some(m) = c
        .definition
        .defaults
        .chat
        .and_then(|id| c.definition.models.iter().find(|m| m.id == id))
    {
        let p = c
            .definition
            .providers
            .iter()
            .find(|p| p.id == m.provider_id)
            .ok_or_else(invalid)?;
        return Ok(ProviderConfig {
            enabled: c.definition.enabled && m.enabled && p.enabled,
            protocol: p.protocol.clone(),
            base_url: p.base_url.clone(),
            model: m.model.clone(),
            api_key: c.credentials.get(&p.id).cloned().unwrap_or_default(),
            timeout_ms: p.timeout_ms,
        });
    }
    if let Some(id) = c.legacy_draft_provider_id {
        let p = c
            .definition
            .providers
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(invalid)?;
        return Ok(ProviderConfig {
            enabled: false,
            protocol: p.protocol.clone(),
            base_url: p.base_url.clone(),
            model: String::new(),
            api_key: c.credentials.get(&id).cloned().unwrap_or_default(),
            timeout_ms: p.timeout_ms,
        });
    }
    Ok(ProviderConfig::default())
}

/// Applies a legacy provider edit to the catalog.
///
/// Returns the updated catalog and the effective configuration. The caller owns the
/// revision bump, validation and persistence, because those differ per engine and must
/// happen inside that engine's transaction.
pub(crate) fn apply(
    mut c: SavedCatalog,
    mut new: ProviderConfig,
    key: Option<String>,
) -> AppResult<(SavedCatalog, ProviderConfig)> {
    let selected = c
        .definition
        .defaults
        .chat
        .and_then(|id| c.definition.models.iter().position(|m| m.id == id));
    let provider_id = if let Some(index) = selected {
        c.definition.models[index].provider_id
    } else if let Some(id) = c.legacy_draft_provider_id {
        id
    } else {
        let id = Uuid::new_v4();
        c.legacy_draft_provider_id = Some(id);
        c.definition.providers.push(AiProviderDefinition {
            id,
            name: "Legacy AI provider".into(),
            enabled: true,
            protocol: new.protocol.clone(),
            base_url: new.base_url.clone(),
            timeout_ms: new.timeout_ms,
        });
        id
    };
    new.api_key =
        key.unwrap_or_else(|| c.credentials.get(&provider_id).cloned().unwrap_or_default());
    new.validate()?;
    let p = c
        .definition
        .providers
        .iter_mut()
        .find(|p| p.id == provider_id)
        .ok_or_else(invalid)?;
    p.protocol = new.protocol.clone();
    p.base_url = new.base_url.clone();
    p.timeout_ms = new.timeout_ms;
    c.credentials.insert(provider_id, new.api_key.clone());
    c.definition.enabled = new.enabled;
    if let Some(index) = selected {
        c.definition.models[index].model = new.model.clone();
    } else if !new.model.trim().is_empty() {
        c.legacy_draft_provider_id = None;
        let id = Uuid::new_v4();
        let first = c.definition.models.is_empty();
        c.definition.models.push(AiModelDefinition {
            id,
            provider_id,
            label: "Default model".into(),
            model: new.model.clone(),
            enabled: true,
            budget: budget(),
        });
        c.definition.defaults.chat = Some(id);
        if first {
            c.definition.defaults.writing = Some(id);
            c.definition.defaults.notes = Some(id);
        }
    }
    validate_saved(&c)?;
    Ok((c, new))
}
