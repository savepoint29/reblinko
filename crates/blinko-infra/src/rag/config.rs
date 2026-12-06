use super::provider::OpenAiEmbeddingProvider;
use blinko_core::{AppError, AppResult};
use sqlx::{FromRow, PgConnection, PgPool};
use std::time::Duration;
#[derive(Clone, Debug, FromRow)]
pub struct Generation {
    pub id: i64,
    pub state: String,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub dimensions: i32,
    pub timeout_ms: i64,
    pub chunk_version: i32,
    pub scan_cursor: i32,
    pub scan_max_id: i32,
    pub scan_complete: bool,
}
impl Generation {
    pub fn provider(&self) -> AppResult<OpenAiEmbeddingProvider> {
        OpenAiEmbeddingProvider::new(
            &self.base_url,
            &self.api_key,
            Duration::from_millis(u64::try_from(self.timeout_ms).map_err(|_| invalid())?),
        )
        .map_err(|_| invalid())
    }
}
#[derive(Clone)]
pub struct Config {
    pub enabled: bool,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub dimensions: i32,
    pub timeout_ms: i64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            protocol: "openai-compatible".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: String::new(),
            api_key: String::new(),
            dimensions: 1536,
            timeout_ms: 60000,
        }
    }
}
impl Config {
    pub fn validate(&self) -> AppResult<()> {
        if self.protocol != "openai-compatible"
            || (self.enabled && self.model.trim().is_empty())
            || self.model.len() > 512
            || self.model.chars().any(char::is_control)
            || !(1..=2048).contains(&self.dimensions)
            || !(1000..=3600000).contains(&self.timeout_ms)
            || self.api_key.len() > 8192
            || self.base_url.len() > 2048
        {
            return Err(invalid());
        }
        OpenAiEmbeddingProvider::new(
            &self.base_url,
            &self.api_key,
            Duration::from_millis(self.timeout_ms as u64),
        )
        .map_err(|_| invalid())?;
        Ok(())
    }
}
pub(super) fn invalid() -> AppError {
    AppError::InvalidInput("invalid embedding configuration".into())
}
pub fn db(_: impl std::fmt::Display) -> AppError {
    AppError::unavailable("RAG database", "storage operation failed")
}
pub async fn generation(pool: &PgPool, id: i64) -> AppResult<Generation> {
    sqlx::query_as("SELECT * FROM rag_generations WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .map_err(db)
}
pub async fn desired(pool: &PgPool) -> AppResult<Config> {
    let (enabled, id): (bool, Option<i64>) =
        sqlx::query_as("SELECT enabled,desired_generation FROM rag_settings WHERE id=1")
            .fetch_one(pool)
            .await
            .map_err(db)?;
    if let Some(id) = id {
        let g = generation(pool, id).await?;
        Ok(Config {
            enabled,
            protocol: g.protocol,
            base_url: g.base_url,
            model: g.model,
            api_key: g.api_key,
            dimensions: g.dimensions,
            timeout_ms: g.timeout_ms,
        })
    } else {
        Ok(Config {
            enabled,
            ..Config::default()
        })
    }
}
pub async fn active(pool: &PgPool) -> AppResult<Generation> {
    let (enabled, id): (bool, Option<i64>) =
        sqlx::query_as("SELECT enabled,active_generation FROM rag_settings WHERE id=1")
            .fetch_one(pool)
            .await
            .map_err(db)?;
    if !enabled {
        return Err(AppError::unavailable("RAG", "embedding is disabled"));
    }
    generation(
        pool,
        id.ok_or_else(|| AppError::unavailable("RAG", "build an embedding index first"))?,
    )
    .await
}
pub(super) async fn insert(
    connection: &mut PgConnection,
    c: &Config,
    state: &str,
) -> AppResult<i64> {
    sqlx::query_scalar("INSERT INTO rag_generations(state,protocol,base_url,model,api_key,dimensions,timeout_ms) VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING id").bind(state).bind(&c.protocol).bind(&c.base_url).bind(&c.model).bind(&c.api_key).bind(c.dimensions).bind(c.timeout_ms).fetch_one(connection).await.map_err(db)
}
pub async fn update(pool: &PgPool, mut c: Config, key: Option<String>) -> AppResult<Config> {
    let mut tx = pool.begin().await.map_err(db)?;
    let previous: Option<i64> =
        sqlx::query_scalar("SELECT desired_generation FROM rag_settings WHERE id=1 FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    c.api_key = match key {
        Some(key) => key,
        None => match previous {
            Some(id) => sqlx::query_scalar("SELECT api_key FROM rag_generations WHERE id=$1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?,
            None => String::new(),
        },
    };
    c.validate()?;
    sqlx::query("UPDATE rag_generations SET state='retired' WHERE state IN ('building','failed')")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let id = insert(&mut tx, &c, "configured").await?;
    sqlx::query("UPDATE rag_settings SET enabled=$1,desired_generation=$2 WHERE id=1")
        .bind(c.enabled)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(c)
}
