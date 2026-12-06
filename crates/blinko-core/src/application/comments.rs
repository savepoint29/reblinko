use std::sync::Arc;

use crate::{
    AppResult,
    domain::comment::{Comment, CommentList, NewComment},
    ports::comments::CommentRepository,
};

#[derive(Clone)]
pub struct CommentService {
    repository: Arc<dyn CommentRepository>,
}

impl CommentService {
    #[must_use]
    pub fn new(repository: Arc<dyn CommentRepository>) -> Self {
        Self { repository }
    }

    pub async fn create(
        &self,
        viewer_account_id: Option<i64>,
        comment: &NewComment,
    ) -> AppResult<()> {
        validate_content(&comment.content)?;
        self.repository.create(viewer_account_id, comment).await
    }

    pub async fn list(
        &self,
        viewer_account_id: Option<i64>,
        note_id: i64,
        page: u32,
        size: u32,
        ascending: bool,
    ) -> AppResult<CommentList> {
        self.repository
            .list(viewer_account_id, note_id, page, size, ascending)
            .await
    }

    pub async fn count(&self, account_id: i64, note_id: i64) -> AppResult<i64> {
        self.repository.count(account_id, note_id).await
    }

    pub async fn update(
        &self,
        account_id: i64,
        comment_id: i64,
        content: &str,
    ) -> AppResult<Comment> {
        validate_content(content)?;
        self.repository
            .update(account_id, comment_id, content)
            .await
    }

    pub async fn delete(&self, account_id: i64, comment_id: i64) -> AppResult<bool> {
        self.repository.delete(account_id, comment_id).await
    }
}

fn validate_content(content: &str) -> AppResult<()> {
    if content.trim().is_empty() || content.len() > 1_000_000 {
        return Err(crate::AppError::InvalidInput(
            "comment content must be nonempty and at most 1 MB".into(),
        ));
    }
    Ok(())
}
