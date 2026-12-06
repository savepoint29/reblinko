//! A separate HTTP namespace sharing the existing owner admission and run leases.
mod stream;
use crate::{ApiError, authenticated_account_id};
use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State, rejection::JsonRejection},
    routing::{get, post},
};
use blinko_contract::{
    agent as dto,
    conversations::{ConversationPageQuery, DeleteConversationRequest, RenameConversationRequest},
};
use blinko_core::{
    AppError, AppResult, RequestContext,
    domain::{
        agent_execution::{AgentDecision, CreateAgentRunInput},
        conversations::{
            Conversation, ConversationPage, GenerationParameters, MessagePage, StoredRun,
        },
    },
};
use blinko_infra::{agent::AgentRemoteTools, mcp::client::Policy};
use std::sync::Arc;
use uuid::Uuid;
#[derive(Clone)]
pub(super) struct AgentState {
    pub repo: Arc<dyn blinko_core::ports::agent::AgentExecutionRepository>,
    pub notes: Arc<dyn blinko_core::ports::agent::AgentNoteToolRepository>,
    /// Remote MCP tools, which have no embedded implementation yet.
    ///
    /// `None` is not a silent degradation: the route that needs it answers "not
    /// implemented for this backend", and a run that reaches a remote tool fails with a
    /// named code rather than a fabricated result.
    pub remote: Option<Arc<AgentRemoteTools>>,
    /// Needed where a request reads the model catalog, which is not part of the port.
    pub database: crate::DatabaseHandle,
}
pub(super) fn project<T: serde::de::DeserializeOwned>(
    value: &impl serde::Serialize,
) -> AppResult<T> {
    serde_json::from_value(
        serde_json::to_value(value)
            .map_err(|_| AppError::Internal("Invalid Agent projection".into()))?,
    )
    .map_err(|_| AppError::Internal("Invalid Agent projection".into()))
}
fn input<T>(body: Result<Json<T>, JsonRejection>) -> AppResult<T> {
    body.map(|Json(value)| value)
        .map_err(|_| AppError::InvalidInput("Invalid Agent request".into()))
}
fn uuid(value: &str) -> AppResult<Uuid> {
    Uuid::parse_str(value).map_err(|_| AppError::InvalidInput("Invalid Agent identifier".into()))
}
pub fn router<S: Clone + Send + Sync + 'static>(database: crate::DatabaseHandle) -> Router<S> {
    router_with_policy(database, Policy::from_env())
}
pub fn router_with_policy<S: Clone + Send + Sync + 'static>(
    database: crate::DatabaseHandle,
    policy: Policy,
) -> Router<S> {
    let state = AgentState {
        repo: database.agent_repository(),
        notes: database.agent_note_tools(),
        remote: database.agent_remote_tools(policy),
        database,
    };
    Router::new()
        .route("/api/v2/ai/agent/conversations", get(list).post(create))
        .route(
            "/api/v2/ai/agent/conversations/{id}",
            get(detail).patch(rename).delete(delete),
        )
        .route(
            "/api/v2/ai/agent/conversations/{id}/messages",
            get(messages),
        )
        .route("/api/v2/ai/agent/conversations/{id}/runs", post(create_run))
        .route("/api/v2/ai/agent/runs/{id}", get(get_run))
        .route(
            "/api/v2/ai/agent/runs/{id}/stream",
            post(stream::stream_run),
        )
        .route("/api/v2/ai/agent/runs/{id}/cancel", post(cancel))
        .route("/api/v2/ai/agent/runs/{id}/steps", get(steps))
        .route("/api/v2/ai/agent/steps/{id}/decision", post(decide))
        .route("/api/v2/ai/agent/steps/{id}/answer", post(answer))
        .route("/api/v2/ai/agent/tools", get(tools))
        .route("/api/v2/ai/agent/servers/{id}/tools", post(discover))
        .with_state(state)
}
async fn list(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Query(q): Query<ConversationPageQuery>,
) -> Result<Json<ConversationPage>, ApiError> {
    Ok(Json(
        s.repo
            .conversations()
            .list(
                authenticated_account_id(&c)?,
                q.cursor,
                q.limit.unwrap_or(50),
            )
            .await?,
    ))
}
async fn create(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    body: Result<Json<dto::CreateAgentConversationRequest>, JsonRejection>,
) -> Result<Json<Conversation>, ApiError> {
    Ok(Json(
        s.repo
            .create_conversation(authenticated_account_id(&c)?, input(body)?.title)
            .await?,
    ))
}
async fn detail(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<Conversation>, ApiError> {
    Ok(Json(
        s.repo
            .conversations()
            .get(authenticated_account_id(&c)?, id)
            .await?,
    ))
}
async fn rename(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    body: Result<Json<RenameConversationRequest>, JsonRejection>,
) -> Result<Json<Conversation>, ApiError> {
    let q = input(body)?;
    Ok(Json(
        s.repo
            .conversations()
            .rename(
                authenticated_account_id(&c)?,
                id,
                q.expected_version,
                q.title,
            )
            .await?,
    ))
}
async fn delete(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    body: Result<Json<DeleteConversationRequest>, JsonRejection>,
) -> Result<axum::http::StatusCode, ApiError> {
    s.repo
        .conversations()
        .delete(
            authenticated_account_id(&c)?,
            id,
            input(body)?.expected_version,
        )
        .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
async fn messages(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    Query(q): Query<ConversationPageQuery>,
) -> Result<Json<MessagePage>, ApiError> {
    Ok(Json(
        s.repo
            .messages(
                authenticated_account_id(&c)?,
                id,
                q.cursor,
                q.limit.unwrap_or(100),
            )
            .await?,
    ))
}
async fn create_run(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    body: Result<Json<dto::CreateAgentRunRequest>, JsonRejection>,
) -> Result<Json<dto::AgentRunResponse>, ApiError> {
    let owner = authenticated_account_id(&c)?;
    let q = input(body)?;
    let tools = project(&q.tools)?;
    let result = s
        .repo
        .create_run(
            owner,
            id,
            CreateAgentRunInput {
                capabilities_version: q.capabilities_version,
                timezone: q.timezone,
                run_id: uuid(&q.run_id)?,
                text: q.text,
                expected_version: q.expected_version,
                model_id: q.model_id.as_deref().map(uuid).transpose()?,
                parameters: GenerationParameters {
                    temperature: q.parameters.temperature,
                    max_output_tokens: q.parameters.max_output_tokens,
                    top_k: None,
                },
                tools,
            },
        )
        .await?;
    Ok(Json(project(&result)?))
}
async fn get_run(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<dto::AgentRunResponse>, ApiError> {
    Ok(Json(project(
        &s.repo.get_run(authenticated_account_id(&c)?, id).await?,
    )?))
}
async fn cancel(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<StoredRun>, ApiError> {
    Ok(Json(
        s.repo
            .conversations()
            .cancel(authenticated_account_id(&c)?, id)
            .await?,
    ))
}
async fn steps(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<dto::AgentStepResponse>>, ApiError> {
    Ok(Json(project(
        &s.repo.steps(authenticated_account_id(&c)?, id).await?,
    )?))
}
async fn decide(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    body: Result<Json<dto::AgentDecisionRequest>, JsonRejection>,
) -> Result<Json<dto::AgentStepResponse>, ApiError> {
    let owner = authenticated_account_id(&c)?;
    let q = input(body)?;
    let decision = match q.decision.as_str() {
        "approve" => AgentDecision::Approve,
        "deny" => AgentDecision::Deny,
        _ => return Err(AppError::InvalidInput("Invalid Agent decision".into()).into()),
    };
    let committed = s
        .repo
        .decide(owner, id, q.expected_version, decision)
        .await?;
    // Only durable approval changes here; the owned stream executes immutable parameters.
    let step = s
        .repo
        .steps(owner, committed.run_id)
        .await?
        .into_iter()
        .find(|step| step.id == id)
        .ok_or_else(|| AppError::NotFound("Agent step not found".into()))?;
    Ok(Json(project(&step)?))
}
#[derive(serde::Deserialize)]
struct CapabilitiesQuery {
    capabilities_version: Option<u8>,
}
async fn answer(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    body: Result<Json<dto::AgentAnswerRequest>, JsonRejection>,
) -> Result<Json<dto::AgentStepResponse>, ApiError> {
    let q = input(body)?;
    let committed = s
        .repo
        .answer_question(
            authenticated_account_id(&c)?,
            id,
            blinko_core::domain::insights::AgentAnswerInput {
                request_id: uuid(&q.request_id)?,
                expected_version: q.expected_version,
                answer: q.answer,
            },
        )
        .await?;
    let step = s
        .repo
        .steps(authenticated_account_id(&c)?, committed.run_id)
        .await?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| AppError::NotFound("Agent question unavailable".into()))?;
    Ok(Json(project(&step)?))
}
async fn tools(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Query(q): Query<CapabilitiesQuery>,
) -> Result<Json<dto::AgentToolsResponse>, ApiError> {
    let version = q.capabilities_version.unwrap_or(1);
    if ![1, 2].contains(&version) {
        return Err(AppError::InvalidInput("Unknown Agent capabilities version".into()).into());
    }
    let owner = authenticated_account_id(&c)?;
    Ok(Json(dto::AgentToolsResponse {
        capabilities_version: version,
        builtin: project(
            &blinko_core::application::agent::tools::builtin_tool_definitions()
                .into_iter()
                .filter(|t| {
                    version == 2
                        || !matches!(
                            t.name.as_str(),
                            "notes.summarize_range" | "notes.stats" | "interaction.ask_user"
                        )
                })
                .collect::<Vec<_>>(),
        )?,
        remote: project(&s.repo.directory(owner).await?)?,
    }))
}
async fn discover(
    State(s): State<AgentState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<dto::AgentToolDefinition>>, ApiError> {
    let Some(remote) = s.remote.as_ref() else {
        return Err(ApiError::from(AppError::unavailable(
            "agent",
            "remote MCP tools are not implemented for this backend",
        )));
    };
    Ok(Json(project(
        &remote.discover(authenticated_account_id(&c)?, id).await?,
    )?))
}
