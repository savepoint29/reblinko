//! Provider-independent catalog policy; credentials never enter these definitions.
use crate::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiFeature {
    Chat,
    Writing,
    Notes,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiProviderDefinition {
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub timeout_ms: u64,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelBudget {
    pub context_window: u64,
    pub default_output_tokens: u64,
    pub max_output_tokens: u64,
}
impl Default for ModelBudget {
    fn default() -> Self {
        Self {
            context_window: 16000,
            default_output_tokens: 2048,
            max_output_tokens: 2048,
        }
    }
}
impl ModelBudget {
    pub(crate) fn validate(&self) -> AppResult<()> {
        if !(4096..=262144).contains(&self.context_window)
            || !(1..=16384).contains(&self.default_output_tokens)
            || !(1..=16384).contains(&self.max_output_tokens)
            || self.default_output_tokens > self.max_output_tokens
            || self.max_output_tokens >= self.context_window
        {
            return Err(AppError::InvalidInput("invalid AI model budget".into()));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiModelDefinition {
    pub id: Uuid,
    pub provider_id: Uuid,
    pub label: String,
    pub model: String,
    pub enabled: bool,
    pub budget: ModelBudget,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AiDefaults {
    pub chat: Option<Uuid>,
    pub writing: Option<Uuid>,
    pub notes: Option<Uuid>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiCatalog {
    pub revision: i64,
    pub enabled: bool,
    pub providers: Vec<AiProviderDefinition>,
    pub models: Vec<AiModelDefinition>,
    pub defaults: AiDefaults,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelSelection {
    pub provider_id: Option<Uuid>,
    pub model_id: Option<Uuid>,
    pub provider_name: String,
    pub model_label: String,
    pub model: String,
    pub protocol: String,
    pub configuration_revision: Option<i64>,
    pub budget: ModelBudget,
}
pub fn validate_catalog(c: &AiCatalog) -> AppResult<()> {
    let invalid = || AppError::InvalidInput("invalid AI catalog".into());
    let name_ok = |s: &str| {
        !s.trim().is_empty() && s.chars().count() <= 100 && !s.chars().any(char::is_control)
    };
    if c.revision < 1 || c.providers.len() > 32 || c.models.len() > 128 {
        return Err(invalid());
    }
    let mut providers = HashSet::new();
    for p in &c.providers {
        if p.id.is_nil()
            || !providers.insert(p.id)
            || !name_ok(&p.name)
            || p.protocol != "openai-compatible"
            || !(1000..=3600000).contains(&p.timeout_ms)
            || p.base_url.len() > 2048
            || p.base_url.chars().any(char::is_control)
        {
            return Err(invalid());
        }
    }
    let mut models = HashSet::new();
    for m in &c.models {
        m.budget.validate()?;
        if m.id.is_nil()
            || !models.insert(m.id)
            || !providers.contains(&m.provider_id)
            || !name_ok(&m.label)
            || m.model.len() > 512
            || m.model.chars().any(char::is_control)
            || (c.enabled && m.enabled && m.model.trim().is_empty())
        {
            return Err(invalid());
        }
    }
    for id in [c.defaults.chat, c.defaults.writing, c.defaults.notes] {
        match id {
            Some(id) => {
                let m = c.models.iter().find(|m| m.id == id).ok_or_else(invalid)?;
                let p = c
                    .providers
                    .iter()
                    .find(|p| p.id == m.provider_id)
                    .ok_or_else(invalid)?;
                if c.enabled && (!m.enabled || !p.enabled) {
                    return Err(invalid());
                }
            }
            None if c.enabled => return Err(invalid()),
            None => {}
        }
    }
    Ok(())
}
