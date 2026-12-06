use crate::{
    AppError, AppResult,
    domain::embedding::{EmbeddingRequest, EmbeddingResult, validate_vectors},
    ports::embedding::EmbeddingProvider,
};
use std::sync::Arc;
pub const CHUNK_VERSION: i32 = 1;
pub const CHUNK_CHARS: usize = 800;
pub const CHUNK_OVERLAP: usize = 80;
#[derive(Clone)]
pub struct EmbeddingService {
    provider: Arc<dyn EmbeddingProvider>,
}
impl EmbeddingService {
    pub fn new(provider: Arc<dyn EmbeddingProvider>) -> Self {
        Self { provider }
    }
    pub async fn embed(&self, request: EmbeddingRequest) -> EmbeddingResult<Vec<Vec<f32>>> {
        request.validate()?;
        let count = request.texts.len();
        let dimensions = request.dimensions;
        let result = self.provider.embed(request).await?;
        validate_vectors(&result, count, dimensions)?;
        Ok(result)
    }
}
/// Stable Unicode scalar boundaries, bounded overlapping chunks; no empty trailing chunk.
pub fn chunk_text(text: &str) -> AppResult<Vec<String>> {
    if text.trim().is_empty() {
        return Ok(vec![]);
    }
    if text.chars().count() > CHUNK_CHARS + 127 * (CHUNK_CHARS - CHUNK_OVERLAP) {
        return Err(AppError::InvalidInput(
            "note exceeds embedding chunk limit".into(),
        ));
    }
    let chars: Vec<char> = text.chars().collect();
    let mut result = Vec::new();
    let mut start = 0;
    loop {
        let end = (start + CHUNK_CHARS).min(chars.len());
        let part: String = chars[start..end].iter().collect();
        if !part.trim().is_empty() {
            result.push(part);
        }
        if result.len() > 128 {
            return Err(AppError::InvalidInput(
                "note exceeds embedding chunk limit".into(),
            ));
        }
        if end == chars.len() {
            break;
        }
        start = end - CHUNK_OVERLAP;
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_overlap_and_terminal_boundaries() {
        let text = "你🙂".repeat(800);
        let chunks = chunk_text(&text).unwrap();
        assert_eq!(
            chunks.iter().map(|s| s.chars().count()).collect::<Vec<_>>(),
            vec![800, 800, 160]
        );
        assert_eq!(
            chunks[0].chars().skip(720).collect::<String>(),
            chunks[1].chars().take(80).collect::<String>()
        );
        assert!(chunk_text(" ").unwrap().is_empty());
        assert_eq!(chunk_text(&"a".repeat(800)).unwrap().len(), 1);
    }
}
