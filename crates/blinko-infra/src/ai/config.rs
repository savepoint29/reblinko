//! Legacy single-provider facade; projects the saved catalog when present.
//! No secret-bearing Debug or error payloads.
use super::OpenAiCompatibleProvider;
use blinko_core::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
/// Key of the legacy single-provider row, shared by both engines.
pub(crate) const LEGACY_KEY: &str = "p6.ai.provider.v1";

#[derive(Clone, Deserialize, Serialize)]
pub struct ProviderConfig {
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout_ms: u64,
}
impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            protocol: "openai-compatible".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: String::new(),
            api_key: String::new(),
            timeout_ms: 60_000,
        }
    }
}
impl ProviderConfig {
    pub fn validate(&self) -> AppResult<()> {
        if self.protocol != "openai-compatible"
            || self.model.len() > 512
            || self.model.chars().any(char::is_control)
            || (self.enabled && self.model.trim().is_empty())
            || self.base_url.len() > 2048
            || self.api_key.len() > 8192
            || self.timeout_ms < 1000
            || self.timeout_ms > 3_600_000
        {
            return Err(invalid());
        }
        self.provider().map(|_| ())
    }
    pub fn provider(&self) -> AppResult<OpenAiCompatibleProvider> {
        OpenAiCompatibleProvider::new(
            &self.base_url,
            &self.api_key,
            Duration::from_millis(self.timeout_ms),
        )
        .map_err(|_| invalid())
    }
    pub fn from_env() -> AppResult<Self> {
        let read =
            |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
        let value = Self {
            enabled: read("BLINKO_AI_ENABLED", "false")
                .parse()
                .map_err(|_| invalid())?,
            protocol: read("BLINKO_AI_PROTOCOL", "openai-compatible"),
            base_url: read("BLINKO_AI_BASE_URL", "https://api.openai.com/v1"),
            model: read("BLINKO_AI_MODEL", ""),
            api_key: read("BLINKO_AI_API_KEY", ""),
            timeout_ms: read("BLINKO_AI_TIMEOUT_MS", "60000")
                .parse()
                .map_err(|_| invalid())?,
        };
        value.validate()?;
        Ok(value)
    }
}
fn invalid() -> AppError {
    AppError::InvalidInput("invalid AI provider configuration".into())
}
fn storage(_: impl std::fmt::Display) -> AppError {
    AppError::unavailable("AI configuration", "storage operation failed")
}
pub(super) async fn read(connection: &mut PgConnection) -> AppResult<Option<ProviderConfig>> {
    let value: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT config FROM config WHERE key = $1 AND \"userId\" IS NULL ORDER BY id DESC LIMIT 1",
    )
    .bind(LEGACY_KEY)
    .fetch_optional(connection)
    .await
    .map_err(storage)?;
    value
        .map(|v| serde_json::from_value(v).map_err(storage))
        .transpose()
}
pub(super) async fn lock(connection: &mut PgConnection) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(6064001)")
        .execute(connection)
        .await
        .map_err(storage)?;
    Ok(())
}
pub(super) async fn write(connection: &mut PgConnection, config: &ProviderConfig) -> AppResult<()> {
    sqlx::query("DELETE FROM config WHERE key = $1 AND \"userId\" IS NULL")
        .bind(LEGACY_KEY)
        .execute(&mut *connection)
        .await
        .map_err(storage)?;
    sqlx::query("INSERT INTO config (key, config, \"userId\") VALUES ($1, $2, NULL)")
        .bind(LEGACY_KEY)
        .bind(serde_json::to_value(config).map_err(storage)?)
        .execute(connection)
        .await
        .map_err(storage)?;
    Ok(())
}
pub async fn load(pool: &PgPool) -> AppResult<ProviderConfig> {
    let mut connection = pool.acquire().await.map_err(storage)?;
    if let Some(c) = super::catalog::read_on(&mut connection).await? {
        return super::catalog::legacy_on(&mut connection, &c).await;
    }
    read(&mut connection)
        .await?
        .ok_or_else(|| storage("missing configuration"))
}
/// Lazy env parsing: saved configuration takes precedence, including disabled state.
pub async fn initialize(pool: &PgPool) -> AppResult<()> {
    let mut tx = pool.begin().await.map_err(storage)?;
    lock(&mut tx).await?;
    if super::catalog::read_on(&mut tx).await?.is_none() && read(&mut tx).await?.is_none() {
        write(&mut tx, &ProviderConfig::from_env()?).await?;
    }
    tx.commit().await.map_err(storage)
}
pub async fn update(
    pool: &PgPool,
    mut config: ProviderConfig,
    key: Option<String>,
) -> AppResult<ProviderConfig> {
    let mut tx = pool.begin().await.map_err(storage)?;
    lock(&mut tx).await?;
    if let Some(c) = super::catalog::read_on(&mut tx).await? {
        let result = super::catalog::update_legacy_on(&mut tx, c, config, key).await?;
        tx.commit().await.map_err(storage)?;
        return Ok(result);
    }
    let previous = read(&mut tx)
        .await?
        .ok_or_else(|| storage("missing configuration"))?;
    config.api_key = key.unwrap_or(previous.api_key);
    config.validate()?;
    write(&mut tx, &config).await?;
    tx.commit().await.map_err(storage)?;
    Ok(config)
}
