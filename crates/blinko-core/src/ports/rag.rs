use crate::{AppResult, domain::rag::RagSource};
use async_trait::async_trait;
#[async_trait]
pub trait RagRepository: Send + Sync {
    async fn search_owned(
        &self,
        account_id: i64,
        generation_id: i64,
        vector: &[f32],
        limit: usize,
    ) -> AppResult<Vec<RagSource>>;
}
