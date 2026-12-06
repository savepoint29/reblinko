use crate::ai::catalog::{SavedCatalog, legacy};
use crate::ai::config::ProviderConfig;
use blinko_core::{AppError, AppResult, domain::ai_catalog::*};
use serde::Deserialize;
use sqlx::{SqliteConnection, SqlitePool};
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
pub(crate) async fn read_on(connection: &mut SqliteConnection) -> AppResult<Option<SavedCatalog>> {
    let value: Option<sqlx::types::Json<serde_json::Value>> = sqlx::query_scalar(
        "SELECT config FROM config WHERE key=?1 AND \"userId\" IS NULL ORDER BY rowid DESC LIMIT 1",
    )
    .bind(KEY)
    .fetch_optional(connection)
    .await
    .map_err(error)?;
    value
        .map(|value| {
            let r: Record = serde_json::from_value(value.0).map_err(error)?;
            Ok(SavedCatalog {
                definition: r.definition,
                credentials: r.credentials,
                legacy_draft_provider_id: r.legacy_draft_provider_id,
            })
        })
        .transpose()
}
pub async fn load_on(connection: &mut SqliteConnection) -> AppResult<SavedCatalog> {
    read_on(connection)
        .await?
        .ok_or_else(|| error("missing catalog"))
}
pub async fn load(pool: &SqlitePool) -> AppResult<SavedCatalog> {
    load_on(&mut *pool.acquire().await.map_err(error)?).await
}
async fn write_on(connection: &mut SqliteConnection, c: &SavedCatalog) -> AppResult<()> {
    let value = serde_json::json!({"definition":c.definition,"credentials":c.credentials,"legacy_draft_provider_id":c.legacy_draft_provider_id});
    sqlx::query("DELETE FROM config WHERE key=?1 AND \"userId\" IS NULL")
        .bind(KEY)
        .execute(&mut *connection)
        .await
        .map_err(error)?;
    sqlx::query("INSERT INTO config(key,config,\"userId\") VALUES(?1,?2,NULL)")
        .bind(KEY)
        .bind(sqlx::types::Json(value))
        .execute(connection)
        .await
        .map_err(error)?;
    Ok(())
}
fn validate_saved(c: &SavedCatalog) -> AppResult<()> {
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
fn budget() -> ModelBudget {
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
pub async fn initialize(pool: &SqlitePool) -> AppResult<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(error)?;

    if read_on(&mut tx).await?.is_none() {
        let previous: Option<sqlx::types::Json<ProviderConfig>> = sqlx::query_scalar("SELECT config FROM config WHERE key='p6.ai.provider.v1' AND \"userId\" IS NULL ORDER BY rowid DESC LIMIT 1")
            .fetch_optional(&mut *tx).await.map_err(error)?;
        let old = previous.map(|v| v.0).unwrap_or_default();
        let c = bootstrap(old);
        validate_saved(&c)?;
        write_on(&mut tx, &c).await?;
    }
    tx.commit().await.map_err(error)
}
pub async fn save_snapshot(
    pool: &SqlitePool,
    expected_revision: i64,
    mut definition: AiCatalog,
    mut keys: HashMap<Uuid, Option<String>>,
) -> AppResult<SavedCatalog> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(error)?;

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
    pool: &SqlitePool,
    expected_revision: i64,
    definition: AiCatalog,
    keys: HashMap<Uuid, Option<String>>,
) -> AppResult<AiCatalog> {
    save_snapshot(pool, expected_revision, definition, keys)
        .await
        .map(|c| c.definition)
}

/// The legacy provider configuration, projected from the stored catalog.
///
/// The projection itself is shared with PostgreSQL (`ai::catalog::legacy`) so both
/// engines answer identically for the same catalog; only the read differs.
pub async fn load_legacy(pool: &SqlitePool) -> AppResult<ProviderConfig> {
    legacy::project(&load(pool).await?)
}

/// Applies a legacy provider edit and keeps both rows in sync.
///
/// The catalog is the source of truth; the `p6.ai.provider.v1` row is retained because
/// older code paths still read it. Both writes share one transaction, so a failure
/// cannot leave the projection describing a catalog that was never stored.
pub async fn update_legacy(
    pool: &SqlitePool,
    new: ProviderConfig,
    key: Option<String>,
) -> AppResult<ProviderConfig> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(error)?;
    let (mut catalog, effective) = legacy::apply(load_on(&mut tx).await?, new, key)?;
    catalog.definition.revision = catalog
        .definition
        .revision
        .checked_add(1)
        .ok_or_else(invalid)?;
    validate_saved(&catalog)?;
    write_on(&mut tx, &catalog).await?;
    sqlx::query("DELETE FROM config WHERE key=?1 AND \"userId\" IS NULL")
        .bind(crate::ai::config::LEGACY_KEY)
        .execute(&mut *tx)
        .await
        .map_err(error)?;
    sqlx::query("INSERT INTO config(key,config,\"userId\") VALUES(?1,?2,NULL)")
        .bind(crate::ai::config::LEGACY_KEY)
        .bind(sqlx::types::Json(&effective))
        .execute(&mut *tx)
        .await
        .map_err(error)?;
    tx.commit().await.map_err(error)?;
    Ok(effective)
}

/// The catalog if one has been stored, mirroring PostgreSQL's `load_optional`.
pub async fn load_optional(pool: &SqlitePool) -> AppResult<Option<SavedCatalog>> {
    read_on(&mut *pool.acquire().await.map_err(error)?).await
}
