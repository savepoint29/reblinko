use crate::{ActorContext, AppResult, domain::tools::*};
use async_trait::async_trait;
#[async_trait]
pub trait ToolProvider: Send + Sync {
    async fn complete(&self, request: ToolRequest) -> AppResult<ToolRound>;
}
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(
        &self,
        actor: &ActorContext,
        name: &str,
        arguments: serde_json::Value,
    ) -> AppResult<ToolOutcome>;
}
