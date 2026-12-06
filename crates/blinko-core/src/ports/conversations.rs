use crate::{AppResult, domain::conversations::*};
use async_trait::async_trait;
use uuid::Uuid;
#[async_trait]
pub trait ConversationRepository: Send + Sync {
    async fn list(
        &self,
        account_id: i64,
        cursor: Option<String>,
        limit: usize,
    ) -> AppResult<ConversationPage>;
    async fn create(
        &self,
        account_id: i64,
        mode: ConversationMode,
        title: String,
    ) -> AppResult<Conversation>;
    async fn get(&self, account_id: i64, id: Uuid) -> AppResult<Conversation>;
    async fn rename(
        &self,
        account_id: i64,
        id: Uuid,
        expected_version: i64,
        title: String,
    ) -> AppResult<Conversation>;
    async fn delete(&self, account_id: i64, id: Uuid, expected_version: i64) -> AppResult<()>;
    async fn messages(
        &self,
        account_id: i64,
        id: Uuid,
        cursor: Option<String>,
        limit: usize,
    ) -> AppResult<MessagePage>;
    async fn create_run(
        &self,
        account_id: i64,
        id: Uuid,
        input: CreateRunInput,
    ) -> AppResult<StoredRun>;
    /// The stored request for a run, used to rebuild it before generation.
    ///
    /// Both engines implemented this outside the port, which kept the streaming path
    /// bound to the concrete PostgreSQL repository.
    async fn input(&self, account_id: i64, id: Uuid) -> AppResult<CreateRunInput>;
    async fn get_run(&self, account_id: i64, id: Uuid) -> AppResult<StoredRun>;
    async fn claim(&self, account_id: i64, id: Uuid) -> AppResult<RunLease>;
    async fn heartbeat(&self, lease: &RunLease) -> AppResult<bool>;
    async fn checkpoint(&self, lease: &RunLease, text: &str, reasoning: &str) -> AppResult<()>;
    async fn set_sources(
        &self,
        lease: &RunLease,
        sources: Vec<ConversationSource>,
    ) -> AppResult<()>;
    async fn finish(&self, lease: &RunLease, outcome: RunOutcome) -> AppResult<()>;
    async fn cancel(&self, account_id: i64, id: Uuid) -> AppResult<StoredRun>;
}
