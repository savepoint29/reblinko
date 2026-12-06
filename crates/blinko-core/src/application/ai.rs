use std::sync::Arc;

use crate::{
    domain::ai::{AiRequest, AiResult},
    ports::ai::{AiProvider, AiProviderStream},
};

/// Shared generation boundary; feature-specific prompts can reuse this service in P6.3.
#[derive(Clone)]
pub struct AiService {
    provider: Arc<dyn AiProvider>,
}

impl AiService {
    #[must_use]
    pub fn new(provider: Arc<dyn AiProvider>) -> Self {
        Self { provider }
    }

    pub async fn stream(&self, request: AiRequest) -> AiResult<AiProviderStream> {
        request.validate()?;
        self.provider.stream(request).await
    }
}
