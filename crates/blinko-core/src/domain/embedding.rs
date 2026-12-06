use thiserror::Error;
#[derive(Clone, Debug, Error, PartialEq)]
pub enum EmbeddingError {
    #[error("invalid embedding input")]
    InvalidInput,
    #[error("invalid embedding provider response")]
    InvalidResponse,
    #[error("embedding provider unavailable")]
    ProviderUnavailable,
    #[error("embedding provider rate limited")]
    RateLimited,
    #[error("embedding provider timed out")]
    Timeout,
    #[error("embedding transport failed")]
    Transport,
}
pub type EmbeddingResult<T> = Result<T, EmbeddingError>;
#[derive(Clone)]
pub struct EmbeddingRequest {
    pub model: String,
    pub dimensions: usize,
    pub texts: Vec<String>,
}
impl EmbeddingRequest {
    pub fn validate(&self) -> EmbeddingResult<()> {
        if self.model.trim().is_empty()
            || self.model.len() > 512
            || !(1..=2048).contains(&self.dimensions)
            || self.texts.is_empty()
            || self.texts.len() > 128
            || self.texts.iter().any(|s| s.trim().is_empty())
            || self.texts.iter().map(String::len).sum::<usize>() > 1024 * 1024
        {
            return Err(EmbeddingError::InvalidInput);
        }
        Ok(())
    }
}
pub fn validate_vectors(
    vectors: &[Vec<f32>],
    count: usize,
    dimensions: usize,
) -> EmbeddingResult<()> {
    if vectors.len() != count
        || vectors.iter().any(|v| {
            v.len() != dimensions
                || v.iter().any(|x| !x.is_finite())
                || v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() == 0.0
        })
    {
        return Err(EmbeddingError::InvalidResponse);
    }
    Ok(())
}
