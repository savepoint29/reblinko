use super::{ResolvedModel, SavedCatalog};
use crate::ai::config::ProviderConfig;
use blinko_core::{AppError, AppResult, domain::ai_catalog::*};
use uuid::Uuid;
fn unavailable() -> AppError {
    AppError::unavailable("AI model", "AI model is unavailable")
}
pub fn resolve(
    c: &SavedCatalog,
    feature: AiFeature,
    requested: Option<Uuid>,
) -> AppResult<ResolvedModel> {
    if !c.definition.enabled {
        return Err(unavailable());
    }
    let id = requested
        .or(match feature {
            AiFeature::Chat => c.definition.defaults.chat,
            AiFeature::Writing => c.definition.defaults.writing,
            AiFeature::Notes => c.definition.defaults.notes,
        })
        .ok_or_else(unavailable)?;
    selected(c, id, false)
}
pub fn resolve_for_test(c: &SavedCatalog, id: Uuid) -> AppResult<ResolvedModel> {
    selected(c, id, true)
}
fn selected(c: &SavedCatalog, id: Uuid, testing: bool) -> AppResult<ResolvedModel> {
    let m = c
        .definition
        .models
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(unavailable)?;
    let p = c
        .definition
        .providers
        .iter()
        .find(|p| p.id == m.provider_id)
        .ok_or_else(unavailable)?;
    if (!testing && (!m.enabled || !p.enabled)) || m.model.trim().is_empty() {
        return Err(unavailable());
    }
    let provider = ProviderConfig {
        enabled: c.definition.enabled,
        protocol: p.protocol.clone(),
        base_url: p.base_url.clone(),
        model: m.model.clone(),
        api_key: c.credentials.get(&p.id).cloned().unwrap_or_default(),
        timeout_ms: p.timeout_ms,
    };
    provider.validate()?;
    let selection = ModelSelection {
        provider_id: Some(p.id),
        model_id: Some(m.id),
        provider_name: p.name.clone(),
        model_label: m.label.clone(),
        model: m.model.clone(),
        protocol: p.protocol.clone(),
        configuration_revision: Some(c.definition.revision),
        budget: m.budget,
    };
    Ok(ResolvedModel {
        provider,
        selection,
    })
}
