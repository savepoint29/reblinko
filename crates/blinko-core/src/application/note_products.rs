use crate::{AppError, AppResult};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryItem {
    pub id: i64,
    pub version: i32,
    pub content: String,
    pub metadata: Option<Value>,
    pub created_at_millis: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub total: i64,
}
pub fn validate_share_targets(owner: i64, targets: &[(i64, bool)]) -> AppResult<()> {
    let mut seen = std::collections::BTreeSet::new();
    if targets.len() > 100
        || targets.iter().any(|(id, _)| {
            *id <= 0 || *id > i64::from(i32::MAX) || *id == owner || !seen.insert(*id)
        })
    {
        return Err(AppError::InvalidInput(
            "invalid internal sharing targets".into(),
        ));
    }
    Ok(())
}
#[async_trait]
pub trait NoteProductRepository: Send + Sync {
    async fn tag_ids(&self, owner: i64, note: i64) -> AppResult<Vec<i64>>;
    async fn history(&self, owner: i64, note: i64, page: u32, size: u32) -> AppResult<HistoryPage>;
    async fn version(&self, owner: i64, note: i64, version: i32) -> AppResult<Option<HistoryItem>>;
    async fn review_ids(&self, owner: i64, random: bool, limit: u32) -> AppResult<Vec<i64>>;
    async fn share(&self, owner: i64, note: i64, targets: &[(i64, bool)]) -> AppResult<()>;
    async fn shares(&self, owner: i64, note: i64) -> AppResult<Vec<(i64, bool)>>;
    async fn access(&self, actor: i64, note: i64, write: bool) -> AppResult<i64>;
}
#[derive(Clone)]
pub struct NoteProductService {
    repo: Arc<dyn NoteProductRepository>,
}
impl NoteProductService {
    #[must_use]
    pub fn new(repo: Arc<dyn NoteProductRepository>) -> Self {
        Self { repo }
    }
    pub async fn tag_ids(&self, actor: i64, note: i64) -> AppResult<Vec<i64>> {
        let owner = self.repo.access(actor, note, false).await?;
        self.repo.tag_ids(owner, note).await
    }
    pub async fn history(
        &self,
        actor: i64,
        note: i64,
        page: u32,
        size: u32,
    ) -> AppResult<HistoryPage> {
        if page == 0 || size == 0 || size > 100 {
            return Err(AppError::InvalidInput(
                "history pagination is 1-based; size 1..100".into(),
            ));
        }
        let owner = self.repo.access(actor, note, false).await?;
        self.repo.history(owner, note, page, size).await
    }
    pub async fn version(&self, actor: i64, note: i64, version: i32) -> AppResult<HistoryItem> {
        let owner = self.repo.access(actor, note, false).await?;
        self.repo
            .version(owner, note, version)
            .await?
            .ok_or_else(|| AppError::NotFound("note version not found".into()))
    }
    pub async fn review_ids(&self, actor: i64, random: bool, limit: u32) -> AppResult<Vec<i64>> {
        if limit == 0 || limit > 100 {
            return Err(AppError::InvalidInput("review limit is 1..100".into()));
        }
        self.repo.review_ids(actor, random, limit).await
    }
    pub async fn share(&self, owner: i64, note: i64, targets: &[(i64, bool)]) -> AppResult<()> {
        validate_share_targets(owner, targets)?;
        self.repo.share(owner, note, targets).await
    }
    pub async fn shares(&self, owner: i64, note: i64) -> AppResult<Vec<(i64, bool)>> {
        self.repo.shares(owner, note).await
    }
    pub async fn access(&self, actor: i64, note: i64, write: bool) -> AppResult<i64> {
        self.repo.access(actor, note, write).await
    }
}
