use async_trait::async_trait;

use crate::{AppResult, domain::tag::Tag};

#[async_trait]
pub trait TagRepository: Send + Sync {
    async fn list(&self, account_id: i64) -> AppResult<Vec<Tag>>;
    async fn find_by_id(&self, id: i64) -> AppResult<Option<Tag>>;
    async fn note_ids_for_tag(&self, account_id: i64, tag_id: i64) -> AppResult<Vec<i64>>;
    async fn delete_only_tag(&self, account_id: i64, tag_id: i64) -> AppResult<()>;
    async fn update_icon(&self, account_id: i64, id: i64, icon: &str) -> AppResult<Tag>;
    async fn update_order(&self, account_id: i64, id: i64, sort_order: i32) -> AppResult<Tag>;
}
