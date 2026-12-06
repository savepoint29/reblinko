use super::SavedCatalog;
use crate::ai::config::{self, ProviderConfig};
use blinko_core::{AppError, AppResult, domain::ai_catalog::*};
use serde::Deserialize;
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use uuid::Uuid;
const KEY: &str = "p_ai.catalog.v1";
fn error(_: impl std::fmt::Display) -> AppError {
    AppError::unavailable("AI catalog", "storage operation failed")
}
fn invalid() -> AppError {
    AppError::InvalidInput("invalid AI catalog".into())
}
#[derive(Deserialize)]
struct Record {
    definition: AiCatalog,
    credentials: HashMap<Uuid, String>,
    #[serde(default)]
    legacy_draft_provider_id: Option<Uuid>,
}
pub(crate) async fn read_on(connection: &mut PgConnection) -> AppResult<Option<SavedCatalog>> {
    let value: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT config FROM config WHERE key=$1 AND \"userId\" IS NULL ORDER BY id DESC LIMIT 1",
    )
    .bind(KEY)
    .fetch_optional(connection)
    .await
    .map_err(error)?;
    value
        .map(|value| {
            let r: Record = serde_json::from_value(value).map_err(error)?;
            Ok(SavedCatalog {
                definition: r.definition,
                credentials: r.credentials,
                legacy_draft_provider_id: r.legacy_draft_provider_id,
            })
        })
        .transpose()
}
pub async fn load_on(connection: &mut PgConnection) -> AppResult<SavedCatalog> {
    read_on(connection)
        .await?
        .ok_or_else(|| error("missing catalog"))
}
pub async fn load(pool: &PgPool) -> AppResult<SavedCatalog> {
    load_on(&mut *pool.acquire().await.map_err(error)?).await
}
async fn write_on(connection: &mut PgConnection, c: &SavedCatalog) -> AppResult<()> {
    let value = serde_json::json!({"definition":c.definition,"credentials":c.credentials,"legacy_draft_provider_id":c.legacy_draft_provider_id});
    sqlx::query("DELETE FROM config WHERE key=$1 AND \"userId\" IS NULL")
        .bind(KEY)
        .execute(&mut *connection)
        .await
        .map_err(error)?;
    sqlx::query("INSERT INTO config(key,config,\"userId\") VALUES($1,$2,NULL)")
        .bind(KEY)
        .bind(value)
        .execute(connection)
        .await
        .map_err(error)?;
    Ok(())
}
pub(crate) fn validate_saved(c: &SavedCatalog) -> AppResult<()> {
    validate_catalog(&c.definition)?;
    if let Some(id) = c.legacy_draft_provider_id
        && (c.definition.defaults.chat.is_some()
            || !c.definition.providers.iter().any(|p| p.id == id)
            || c.definition.models.iter().any(|m| m.provider_id == id))
    {
        return Err(invalid());
    }
    for p in &c.definition.providers {
        ProviderConfig {
            enabled: false,
            protocol: p.protocol.clone(),
            base_url: p.base_url.clone(),
            model: String::new(),
            api_key: c.credentials.get(&p.id).cloned().unwrap_or_default(),
            timeout_ms: p.timeout_ms,
        }
        .validate()?;
    }
    Ok(())
}
pub(crate) fn budget() -> ModelBudget {
    ModelBudget {
        context_window: 16000,
        default_output_tokens: 2048,
        max_output_tokens: 2048,
    }
}
fn bootstrap(old: ProviderConfig) -> SavedCatalog {
    let p = Uuid::new_v4();
    let legacy_draft_provider_id = old.model.trim().is_empty().then_some(p);
    let mut models = Vec::new();
    let mut defaults = AiDefaults::default();
    if !old.model.trim().is_empty() {
        let m = Uuid::new_v4();
        models.push(AiModelDefinition {
            id: m,
            provider_id: p,
            label: "Default model".into(),
            model: old.model,
            enabled: true,
            budget: budget(),
        });
        defaults = AiDefaults {
            chat: Some(m),
            writing: Some(m),
            notes: Some(m),
        };
    }
    SavedCatalog {
        definition: AiCatalog {
            revision: 1,
            enabled: old.enabled,
            providers: vec![AiProviderDefinition {
                id: p,
                name: "Existing AI provider".into(),
                enabled: true,
                protocol: old.protocol,
                base_url: old.base_url,
                timeout_ms: old.timeout_ms,
            }],
            models,
            defaults,
        },
        credentials: HashMap::from([(p, old.api_key)]),
        legacy_draft_provider_id,
    }
}
pub async fn initialize(pool: &PgPool) -> AppResult<()> {
    config::initialize(pool).await?;
    let mut tx = pool.begin().await.map_err(error)?;
    config::lock(&mut tx).await?;
    if read_on(&mut tx).await?.is_none() {
        let old = config::read(&mut tx)
            .await?
            .ok_or_else(|| error("missing legacy configuration"))?;
        let c = bootstrap(old);
        validate_saved(&c)?;
        write_on(&mut tx, &c).await?;
    }
    tx.commit().await.map_err(error)
}
pub async fn save_snapshot(
    pool: &PgPool,
    expected_revision: i64,
    mut definition: AiCatalog,
    mut keys: HashMap<Uuid, Option<String>>,
) -> AppResult<SavedCatalog> {
    let mut tx = pool.begin().await.map_err(error)?;
    config::lock(&mut tx).await?;
    let previous = load_on(&mut tx).await?;
    if previous.definition.revision != expected_revision {
        return Err(AppError::Conflict(
            "AI configuration changed; reload before saving".into(),
        ));
    }
    definition.revision = expected_revision.checked_add(1).ok_or_else(invalid)?;
    let mut credentials = HashMap::new();
    for p in &definition.providers {
        let key = keys
            .remove(&p.id)
            .flatten()
            .unwrap_or_else(|| previous.credentials.get(&p.id).cloned().unwrap_or_default());
        credentials.insert(p.id, key);
    }
    if !keys.is_empty() {
        return Err(invalid());
    }
    // A dedicated blank legacy draft has provenance; arbitrary provider order does not.
    // Once its provider is used by a model, it is no longer an incomplete draft.
    let legacy_draft_provider_id = previous.legacy_draft_provider_id.filter(|id| {
        definition.defaults.chat.is_none()
            && definition.providers.iter().any(|p| p.id == *id)
            && !definition.models.iter().any(|m| m.provider_id == *id)
    });
    let c = SavedCatalog {
        definition,
        credentials,
        legacy_draft_provider_id,
    };
    validate_saved(&c)?;
    write_on(&mut tx, &c).await?;
    tx.commit().await.map_err(error)?;
    Ok(c)
}
pub async fn save(
    pool: &PgPool,
    expected_revision: i64,
    definition: AiCatalog,
    keys: HashMap<Uuid, Option<String>>,
) -> AppResult<AiCatalog> {
    save_snapshot(pool, expected_revision, definition, keys)
        .await
        .map(|c| c.definition)
}

/// Compatibility projection may include keys internally; HTTP public() still strips them.
pub(crate) async fn legacy_on(
    _connection: &mut PgConnection,
    c: &SavedCatalog,
) -> AppResult<ProviderConfig> {
    super::legacy::project(c)
}
pub(crate) async fn update_legacy_on(
    connection: &mut PgConnection,
    c: SavedCatalog,
    new: ProviderConfig,
    key: Option<String>,
) -> AppResult<ProviderConfig> {
    // Shared projection logic, engine-specific persistence: the catalog row and the
    // legacy configuration row are written together inside one transaction.
    let (mut c, new) = super::legacy::apply(c, new, key)?;
    c.definition.revision = c.definition.revision.checked_add(1).ok_or_else(invalid)?;
    validate_saved(&c)?;
    write_on(connection, &c).await?;
    config::write(connection, &new).await?;
    Ok(new)
}

pub async fn load_optional(pool: &PgPool) -> AppResult<Option<SavedCatalog>> {
    read_on(&mut *pool.acquire().await.map_err(error)?).await
}
