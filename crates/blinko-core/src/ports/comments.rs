use async_trait::async_trait;

use crate::{
    AppResult,
    domain::comment::{Comment, CommentList, NewComment},
};

#[async_trait]
pub trait CommentRepository: Send + Sync {
    async fn create(&self, viewer_account_id: Option<i64>, comment: &NewComment) -> AppResult<()>;

    async fn list(
        &self,
        viewer_account_id: Option<i64>,
        note_id: i64,
        page: u32,
        size: u32,
        ascending: bool,
    ) -> AppResult<CommentList>;

    async fn count(&self, account_id: i64, note_id: i64) -> AppResult<i64>;

    async fn update(&self, account_id: i64, comment_id: i64, content: &str) -> AppResult<Comment>;

    async fn delete(&self, account_id: i64, comment_id: i64) -> AppResult<bool>;
}
