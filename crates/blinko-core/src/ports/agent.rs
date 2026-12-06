//! Request-owned tool streaming port, independent of HTTP and Tokio.
use crate::domain::{
    agent::{AgentProviderEvent, AgentRequest, AgentToolDefinition},
    ai::{AiError, AiResult},
};
use crate::ports::conversations::ConversationRepository;
use async_trait::async_trait;
use futures_core::Stream;
use std::{
    pin::Pin,
    task::{Context, Poll},
};
type Source = Pin<Box<dyn Stream<Item = AiResult<AgentProviderEvent>> + Send + 'static>>;
pub struct AgentProviderStream {
    source: Option<Source>,
}
impl AgentProviderStream {
    pub fn new(source: impl Stream<Item = AiResult<AgentProviderEvent>> + Send + 'static) -> Self {
        Self {
            source: Some(Box::pin(source)),
        }
    }
}
impl Stream for AgentProviderStream {
    type Item = AiResult<AgentProviderEvent>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let Some(source) = this.source.as_mut() else {
            return Poll::Ready(None);
        };
        match source.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(event)) => {
                if matches!(&event, Ok(AgentProviderEvent::RoundEnd(_)) | Err(_)) {
                    this.source = None;
                }
                Poll::Ready(Some(event))
            }
            Poll::Ready(None) => {
                this.source = None;
                Poll::Ready(Some(Err(AiError::MalformedStream)))
            }
        }
    }
}
impl futures_core::stream::FusedStream for AgentProviderStream {
    fn is_terminated(&self) -> bool {
        self.source.is_none()
    }
}
#[async_trait]
pub trait AgentProvider: Send + Sync {
    async fn stream(&self, request: AgentRequest) -> AiResult<AgentProviderStream>;
}

use crate::{
    AppResult,
    domain::{agent::AgentRound, agent_execution::*, conversations::RunLease},
};
use uuid::Uuid;
#[async_trait]
pub trait AgentExecutionRepository: Send + Sync {
    async fn create_run(
        &self,
        owner: i64,
        conversation_id: Uuid,
        input: CreateAgentRunInput,
    ) -> AppResult<AgentRunDetails>;
    async fn get_run(&self, owner: i64, id: Uuid) -> AppResult<AgentRunDetails>;
    async fn steps(&self, owner: i64, run_id: Uuid) -> AppResult<Vec<AgentStep>>;
    async fn begin_model_round(&self, lease: &RunLease) -> AppResult<u8>;
    async fn record_round(
        &self,
        lease: &RunLease,
        index: u8,
        response: AgentRound,
        calls: Vec<PreparedAgentCall>,
    ) -> AppResult<Vec<AgentStep>>;
    async fn decide(
        &self,
        owner: i64,
        step_id: Uuid,
        version: i64,
        decision: AgentDecision,
    ) -> AppResult<AgentStep>;
    async fn reserve_step(
        &self,
        lease: &RunLease,
        step_id: Uuid,
        version: i64,
    ) -> AppResult<AgentStep>;
    async fn finish_step(
        &self,
        lease: &RunLease,
        step_id: Uuid,
        outcome: AgentToolOutcome,
    ) -> AppResult<AgentStep>;
    async fn set_phase(&self, lease: &RunLease, phase: AgentPhase) -> AppResult<()>;
    /// Creates an agent conversation. The mode is the repository's decision, so a client
    /// cannot open a chat conversation through an agent route.
    async fn create_conversation(
        &self,
        owner: i64,
        title: String,
    ) -> AppResult<crate::domain::conversations::Conversation>;
    /// Answers a step that asked the user a question, settling it as the answer.
    async fn answer_question(
        &self,
        owner: i64,
        step_id: Uuid,
        input: crate::domain::insights::AgentAnswerInput,
    ) -> AppResult<crate::domain::agent_execution::AgentStep>;
    /// A conversation's messages, with answers masked when their sources are gone.
    async fn messages(
        &self,
        owner: i64,
        conversation: Uuid,
        cursor: Option<String>,
        limit: usize,
    ) -> AppResult<crate::domain::conversations::MessagePage>;
    /// The tools this owner can offer a model before any server-side discovery.
    async fn directory(&self, owner: i64) -> AppResult<Vec<AgentToolDefinition>>;
    /// Whether the note provenance behind a run is still valid.
    async fn insight_status(&self, owner: i64, run_id: Uuid) -> AppResult<String>;
    /// The stored request behind a run, used to rebuild it before generation.
    async fn input(
        &self,
        owner: i64,
        id: Uuid,
    ) -> AppResult<crate::domain::agent_execution::CreateAgentRunInput>;
    /// Milliseconds left before the run's deadline.
    async fn remaining_ms(&self, owner: i64, run_id: Uuid) -> AppResult<u64>;
    /// Milliseconds left on a step's approval window.
    async fn approval_remaining_ms(&self, owner: i64, step_id: Uuid) -> AppResult<u64>;
    /// Carries a previous run's provenance onto this one.
    async fn inherit_insight_sources(
        &self,
        owner: i64,
        run_id: Uuid,
        previous: Uuid,
    ) -> AppResult<bool>;
    /// Settles an approved local step as failed, with the outcome the model will see.
    async fn fail_approved_local(
        &self,
        lease: &RunLease,
        step_id: Uuid,
        outcome: crate::domain::agent_execution::AgentToolOutcome,
    ) -> AppResult<crate::domain::agent_execution::AgentStep>;
    /// Conversation turns that precede this run, and whether any were dropped to fit.
    async fn history(
        &self,
        owner: i64,
        run_id: Uuid,
        max_bytes: usize,
    ) -> AppResult<(
        Vec<crate::application::agent::context::AgentHistoryTurn>,
        bool,
    )>;
    /// The conversation side of an agent run.
    ///
    /// Claiming a lease and sending heartbeats are the same operations a chat run
    /// performs, so the port exposes that repository rather than restating its methods -
    /// two copies would be two places to get fencing wrong.
    fn conversations(&self) -> std::sync::Arc<dyn ConversationRepository>;
}

#[async_trait]
pub trait AgentNoteToolRepository: Send + Sync {
    async fn prepare_target(&self, owner: i64, note_id: i64) -> AppResult<AgentNoteTarget>;
    async fn read(
        &self,
        owner: i64,
        name: &str,
        args: &serde_json::Value,
    ) -> AppResult<AgentToolOutcome>;
    async fn execute_approved(
        &self,
        owner: i64,
        lease: &RunLease,
        step_id: Uuid,
    ) -> AppResult<AgentStep>;
}
