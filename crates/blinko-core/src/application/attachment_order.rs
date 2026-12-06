use crate::{AppError, AppResult};
use async_trait::async_trait;
use std::{collections::BTreeSet, sync::Arc};
#[derive(Clone, Debug, PartialEq)]
pub struct AttachmentOrder {
    pub path: String,
    pub sort_order: i32,
}
pub fn validate_order(updates: &[AttachmentOrder]) -> AppResult<()> {
    let mut paths = BTreeSet::new();
    if updates.is_empty()
        || updates.len() > 1000
        || updates.iter().any(|u| {
            u.path.is_empty()
                || u.path.len() > 4096
                || u.path.chars().any(char::is_control)
                || u.sort_order < 0
                || !paths.insert(&u.path)
        })
    {
        return Err(AppError::InvalidInput(
            "attachment order requires 1..1000 unique paths and nonnegative positions".into(),
        ));
    }
    Ok(())
}
#[async_trait]
pub trait AttachmentOrderRepository: Send + Sync {
    async fn reorder(&self, actor: i64, updates: &[AttachmentOrder]) -> AppResult<()>;
}
#[derive(Clone)]
pub struct AttachmentOrderService {
    repo: Arc<dyn AttachmentOrderRepository>,
}
impl AttachmentOrderService {
    pub fn new(repo: Arc<dyn AttachmentOrderRepository>) -> Self {
        Self { repo }
    }
    pub async fn reorder(&self, actor: i64, updates: &[AttachmentOrder]) -> AppResult<()> {
        if actor <= 0 {
            return Err(AppError::Unauthorized("login required".into()));
        }
        validate_order(updates)?;
        self.repo.reorder(actor, updates).await
    }
}
