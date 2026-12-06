use crate::domain::embedding::{EmbeddingRequest, EmbeddingResult};
use async_trait::async_trait;
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    async fn embed(&self, request: EmbeddingRequest) -> EmbeddingResult<Vec<Vec<f32>>>;
}
