use async_trait::async_trait;
use blinko_core::{
    ActorContext, AppError, AppResult,
    application::agent::{notes::AgentNoteToolService, tools::builtin_tool_definitions},
    domain::{
        agent::AgentToolCall,
        agent_execution::{AgentNoteTarget, AgentStep, AgentToolOutcome},
        conversations::RunLease,
    },
    ports::agent::AgentNoteToolRepository,
};
use futures_util::FutureExt;
use std::sync::Arc;
use uuid::Uuid;
struct Repository;
#[async_trait]
impl AgentNoteToolRepository for Repository {
    async fn prepare_target(&self, owner: i64, note: i64) -> AppResult<AgentNoteTarget> {
        assert_eq!(owner, 42);
        Ok(AgentNoteTarget {
            note_id: note,
            content: "server before".into(),
            content_hash: "hash".into(),
            updated_at_millis: 1,
        })
    }
    async fn read(
        &self,
        _owner: i64,
        _name: &str,
        _args: &serde_json::Value,
    ) -> AppResult<AgentToolOutcome> {
        Err(AppError::Internal("unexpected read".into()))
    }
    async fn execute_approved(
        &self,
        _owner: i64,
        _lease: &RunLease,
        _id: Uuid,
    ) -> AppResult<AgentStep> {
        Err(AppError::Internal("unexpected execute".into()))
    }
}
#[test]
fn proposals_capture_server_target_and_reject_extra_patch_fields() {
    let service = AgentNoteToolService::new(Arc::new(Repository));
    let actor = ActorContext {
        account_id: 42,
        role: "user".into(),
    };
    let tool = builtin_tool_definitions()
        .into_iter()
        .find(|d| d.name == "notes.update_content")
        .unwrap();
    let call = AgentToolCall {
        id: "a".into(),
        name: tool.alias.clone(),
        arguments: serde_json::json!({"note_id":7,"content":"after"}),
    };
    let prepared = service
        .prepare(&actor, &tool, &call)
        .now_or_never()
        .unwrap()
        .unwrap();
    assert_eq!(prepared.target_snapshot.unwrap().content, "server before");
    let mut bad = call;
    bad.arguments["isShare"] = serde_json::json!(true);
    assert!(
        service
            .prepare(&actor, &tool, &bad)
            .now_or_never()
            .unwrap()
            .is_err()
    );
}
