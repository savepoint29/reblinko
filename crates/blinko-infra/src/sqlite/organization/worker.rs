//! Bounded model IO follows the durable dispatch checkpoint, outside transactions.
use super::{Dispatch, Repository};
use crate::{
    jobs::ClaimedJob,
    worker::{JobHandler, JobHandlerRegistry},
};
use async_trait::async_trait;
use blinko_core::{
    AppResult,
    application::ai::AiService,
    domain::ai::{AiError, AiFinishReason},
};
use sqlx::SqlitePool;
use std::{sync::Arc, time::Duration};

pub struct OrganizationJobHandler {
    repository: Repository,
}
impl OrganizationJobHandler {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            repository: Repository::new(pool),
        }
    }
}
pub fn register(registry: &mut JobHandlerRegistry, pool: SqlitePool) -> AppResult<()> {
    registry.register(
        "organization.generate",
        Arc::new(OrganizationJobHandler::new(pool)),
    )
}
#[async_trait]
impl JobHandler for OrganizationJobHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        let Some(Dispatch {
            id,
            content,
            options,
            resolved,
        }) = self.repository.claim(job).await?
        else {
            return Ok(());
        };
        let request = crate::organization::request::build_request(&resolved, content, options)?;
        let mut config = resolved.provider;
        config.timeout_ms = config.timeout_ms.min(60000);
        let provider = match config.provider() {
            Ok(provider) => provider,
            Err(_) => {
                return self
                    .repository
                    .publish(job, id, None, Some("AI provider configuration is invalid."))
                    .await;
            }
        };
        let service = AiService::new(Arc::new(provider));
        let call = tokio::time::timeout(Duration::from_secs(60), service.complete(request));
        tokio::pin!(call);
        let mut poll = tokio::time::interval(Duration::from_millis(500));
        poll.tick().await;
        let response = loop {
            tokio::select! {
                result=&mut call=>break Some(result),
                _=poll.tick()=>{if !self.repository.dispatch_live(job,id).await? {break None;}}
            }
        };
        match response {
            Some(Ok(Ok(done))) if done.finish_reason==AiFinishReason::Stop =>self.repository.publish(job,id,Some(&done.text),None).await,
            Some(Ok(Ok(_)))=>self.repository.publish(job,id,None,Some("Model output was truncated or incomplete.")).await,
            Some(Ok(Err(AiError::Unauthorized|AiError::Forbidden|AiError::ProviderRejected|AiError::InvalidConfiguration|AiError::OutputLimitExceeded|AiError::RateLimited{..})))=>self.repository.publish(job,id,None,Some("AI provider rejected the request or output limit. Check model configuration.")).await,
            _=>self.repository.publish(job,id,None,None).await,
        }
    }
}
