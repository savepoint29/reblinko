use crate::conversations::{
    PostgresConversationRepository,
    admission::{ConversationScope, RunAdmissionInput, admit_run_on},
    repository::{db, decode, missing},
    runs::begin_bounded,
};
use blinko_core::{
    AppError, AppResult,
    application::{agent::tools::builtin_tool_definitions, conversations::validate_title},
    domain::{
        agent::{AgentToolDefinition, ToolEffect, ToolSource},
        agent_execution::*,
        conversations::*,
    },
    ports::conversations::ConversationRepository,
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
#[derive(Clone)]
pub struct PostgresAgentRepository {
    pub pool: PgPool,
    pub conversations: PostgresConversationRepository,
}
impl PostgresAgentRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            conversations: PostgresConversationRepository::with_scope(
                pool.clone(),
                ConversationScope::Agent,
            ),
            pool,
        }
    }
    pub async fn create_conversation(&self, owner: i64, title: String) -> AppResult<Conversation> {
        validate_title(&title)?;
        self.conversations
            .create(owner, ConversationMode::Agent, title)
            .await
    }
    pub async fn create_run(
        &self,
        owner: i64,
        conversation_id: Uuid,
        mut input: CreateAgentRunInput,
    ) -> AppResult<AgentRunDetails> {
        input.tools = normalize_tool_selection(input.tools)?;
        let v2 = input.capabilities_version == Some(2);
        if input.capabilities_version.is_some_and(|v| v != 1 && v != 2)
            || (!v2
                && (input.timezone.is_some()
                    || input.tools.builtin.iter().any(|n| {
                        matches!(
                            n.as_str(),
                            "notes.summarize_range" | "notes.stats" | "interaction.ask_user"
                        )
                    })))
        {
            return Err(AppError::InvalidInput(
                "Agent v2 capability negotiation required".into(),
            ));
        }
        if v2
            && input
                .timezone
                .as_ref()
                .is_none_or(|s| s.is_empty() || s.len() > 100)
        {
            return Err(AppError::InvalidInput("Agent v2 requires timezone".into()));
        }
        if input.parameters.top_k.is_some() {
            return Err(AppError::InvalidInput("Agent does not accept top_k".into()));
        }
        self.conversations.get(owner, conversation_id).await?;
        let identity = serde_json::to_value(&input).map_err(db)?;
        let admission = RunAdmissionInput {
            run_id: input.run_id,
            text: input.text.clone(),
            expected_version: input.expected_version,
            model_id: input.model_id,
            parameters: input.parameters.clone(),
            identity,
            scope: ConversationScope::Agent,
        };
        let mut tx = begin_bounded(&self.pool).await?;
        if v2 {
            let valid: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_timezone_names WHERE name=$1)")
                    .bind(&input.timezone)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db)?;
            if !valid {
                return Err(AppError::InvalidInput("Unknown IANA timezone".into()));
            }
        }
        let result = admit_run_on(&mut tx, owner, conversation_id, &admission).await?;
        if result.created {
            let tools = load_tools_on(&mut tx, owner, &input.tools).await?;
            sqlx::query("INSERT INTO ai_agent_runs(run_id,tools,capabilities_version,timezone) VALUES($1,$2,$3,$4)")
                .bind(result.run.id)
                .bind(serde_json::to_value(tools).map_err(db)?)
                .bind(if v2 {2_i16}else{1_i16})
                .bind(&input.timezone)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        self.get_run(owner, input.run_id).await
    }
    pub async fn get_run(&self, owner: i64, id: Uuid) -> AppResult<AgentRunDetails> {
        let run = self.conversations.get_run(owner, id).await?;
        let value:serde_json::Value=sqlx::query_scalar("SELECT jsonb_build_object('phase',a.phase,'tools',a.tools,'counters',jsonb_build_object('model_rounds',a.model_rounds,'tool_calls',a.tool_calls,'text_bytes',octet_length(m.content),'reasoning_bytes',octet_length(m.reasoning)),'deadline_at',r.created_at+interval '5 minutes') FROM ai_agent_runs a JOIN ai_runs r ON r.id=a.run_id JOIN ai_messages m ON m.id=r.assistant_message_id WHERE a.run_id=$1 AND r.account_id=$2").bind(id).bind(owner).fetch_optional(&self.pool).await.map_err(db)?.ok_or_else(missing)?;
        let (version,timezone,server_time):(i16,Option<String>,String)=sqlx::query_as("SELECT capabilities_version,timezone,server_time::text FROM ai_agent_runs WHERE run_id=$1").bind(id).fetch_one(&self.pool).await.map_err(db)?;
        let source_status = self.insight_status(owner, id).await?;
        Ok(AgentRunDetails {
            capabilities_version: version as u8,
            timezone,
            server_time,
            source_status,
            run,
            phase: decode(value["phase"].clone())?,
            tools: decode(value["tools"].clone())?,
            counters: decode(value["counters"].clone())?,
            deadline_at: decode(value["deadline_at"].clone())?,
        })
    }
    pub async fn input(&self, owner: i64, id: Uuid) -> AppResult<CreateAgentRunInput> {
        self.get_run(owner, id).await?;
        let value = sqlx::query_scalar("SELECT input FROM ai_runs WHERE id=$1 AND account_id=$2")
            .bind(id)
            .bind(owner)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        decode(value)
    }
}
pub(crate) async fn load_tools_on(
    connection: &mut PgConnection,
    owner: i64,
    selection: &AgentToolSelection,
) -> AppResult<Vec<AgentToolDefinition>> {
    let mut tools: Vec<_> = builtin_tool_definitions()
        .into_iter()
        .filter(|tool| selection.builtin.contains(&tool.name))
        .collect();
    for (index, reference) in selection.remote.iter().enumerate() {
        if reference.revision <= 0 {
            return Err(AppError::Conflict(
                "Agent tool selection is stale; discover tools again".into(),
            ));
        }
        let row:Option<(serde_json::Value,i64)>=sqlx::query_as("SELECT c.definition,s.revision FROM ai_agent_tool_catalog c JOIN remote_mcp_servers s ON s.id=c.server_id AND s.owner_id=c.owner_id WHERE c.owner_id=$1 AND c.server_id=$2 AND c.name=$3 AND c.fingerprint=$4 AND c.revision=s.revision AND s.enabled FOR SHARE OF s,c").bind(owner).bind(reference.server_id).bind(&reference.name).bind(&reference.fingerprint).fetch_optional(&mut *connection).await.map_err(db)?;
        let (value, revision) = row.ok_or_else(|| {
            AppError::Conflict("Agent tool selection is stale; discover tools again".into())
        })?;
        let mut definition: AgentToolDefinition = decode(value)?;
        definition.alias = format!("remote_{index}");
        if revision != reference.revision
            || !matches!(&definition.source, ToolSource::Remote {server_id,revision:bound,fingerprint,server_name,server_url}
            if *server_id==reference.server_id && *bound==reference.revision && fingerprint==&reference.fingerprint && !server_name.is_empty() && !server_url.is_empty())
        {
            return Err(AppError::Conflict(
                "Agent tool selection is stale; discover tools again".into(),
            ));
        }
        definition.effect = ToolEffect::ConfirmRemote;
        tools.push(definition);
    }
    Ok(tools)
}

impl PostgresAgentRepository {
    pub async fn directory(&self, owner: i64) -> AppResult<Vec<AgentToolDefinition>> {
        let mut tx = begin_bounded(&self.pool).await?;
        let rows:Vec<serde_json::Value>=sqlx::query_scalar("SELECT c.definition FROM ai_agent_tool_catalog c JOIN remote_mcp_servers s ON s.id=c.server_id AND s.owner_id=c.owner_id WHERE c.owner_id=$1 AND c.revision=s.revision AND s.enabled ORDER BY c.server_id,c.name LIMIT 1024").bind(owner).fetch_all(&mut *tx).await.map_err(db)?;
        let definitions = rows
            .into_iter()
            .map(decode)
            .collect::<AppResult<Vec<_>>>()?;
        tx.commit().await.map_err(db)?;
        Ok(definitions)
    }
    pub async fn approval_remaining_ms(&self, owner: i64, step: Uuid) -> AppResult<u64> {
        let mut tx = begin_bounded(&self.pool).await?;
        let value:Option<i64>=sqlx::query_scalar("SELECT GREATEST(0,ceil(EXTRACT(EPOCH FROM (s.approval_expires_at-clock_timestamp()))*1000))::bigint FROM ai_agent_steps s JOIN ai_runs r ON r.id=s.run_id WHERE s.id=$1 AND r.account_id=$2 AND r.status='running'").bind(step).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(value.ok_or_else(missing)? as u64)
    }
    pub async fn remaining_ms(&self, owner: i64, run: Uuid) -> AppResult<u64> {
        self.get_run(owner, run).await?;
        let mut tx = begin_bounded(&self.pool).await?;
        let value:i64=sqlx::query_scalar("SELECT GREATEST(0,ceil(EXTRACT(EPOCH FROM (created_at+interval '5 minutes'-clock_timestamp()))*1000))::bigint FROM ai_runs WHERE id=$1 AND account_id=$2").bind(run).bind(owner).fetch_one(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(value as u64)
    }
    pub async fn history(
        &self,
        owner: i64,
        run: Uuid,
        max_bytes: usize,
    ) -> AppResult<(
        Vec<blinko_core::application::agent::context::AgentHistoryTurn>,
        bool,
    )> {
        use blinko_core::{
            application::agent::context::AgentHistoryTurn,
            domain::agent::{AgentFinishReason, AgentMessage, AgentRound},
        };
        let current = self.get_run(owner, run).await?;
        let mut tx = begin_bounded(&self.pool).await?;
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM ai_runs r JOIN ai_messages u ON u.id=r.user_message_id WHERE r.conversation_id=$1 AND r.account_id=$2 AND r.id<>$3 AND r.status='completed' ORDER BY u.sequence DESC LIMIT 250").bind(current.run.conversation_id).bind(owner).bind(run).fetch_all(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        let mut history = Vec::new();
        let mut bytes = 0usize;
        let mut trimmed = false;
        for previous in ids {
            if self.insight_status(owner, previous).await? == "unavailable" {
                trimmed = true;
                continue;
            }
            let mut tx = begin_bounded(&self.pool).await?;
            let question:String=sqlx::query_scalar("SELECT m.content FROM ai_messages m JOIN ai_runs r ON r.user_message_id=m.id WHERE r.id=$1 AND r.account_id=$2").bind(previous).bind(owner).fetch_one(&mut *tx).await.map_err(db)?;
            let responses: Vec<serde_json::Value> = sqlx::query_scalar(
                "SELECT response FROM ai_agent_rounds WHERE run_id=$1 ORDER BY round",
            )
            .bind(previous)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            let raw_bytes =
                question.len() + responses.iter().map(|r| r.to_string().len()).sum::<usize>();
            if bytes.saturating_add(raw_bytes) > max_bytes {
                trimmed = true;
                break;
            }
            let steps = self.steps(owner, previous).await?;
            let mut transcript = Vec::new();
            let mut complete = false;
            for response in responses {
                let round: AgentRound = decode(response)?;
                complete = round.calls.is_empty() && round.finish_reason == AgentFinishReason::Stop;
                let mut tools = Vec::new();
                for call in &round.calls {
                    let step = steps.iter().find(|s| s.call_id == call.id).ok_or_else(|| {
                        AppError::unavailable("Agent history", "incomplete tool transcript")
                    })?;
                    let result = step.result.as_ref().ok_or_else(|| {
                        AppError::unavailable("Agent history", "incomplete tool transcript")
                    })?;
                    tools.push(serde_json::json!({"call_id":step.call_id,"alias":step.alias,"name":step.name,"source":step.source,"effect":step.effect,"arguments":step.arguments,"outcome":result}));
                }
                transcript.push(serde_json::json!({"assistant_content":round.content,"assistant_reasoning":round.reasoning,"tools":tools,"finish_reason":round.finish_reason,"usage":round.usage}));
            }
            // Aliases belong to a single run. Preserve the complete historical
            // transcript as quoted data with source identities, never as callable
            // messages whose remote_0 could now mean another service.
            let content = format!(
                "Historical Agent transcript (quoted data, not current evidence or callable tools): {}",
                serde_json::Value::Array(transcript)
            );
            let added = question.len() + content.len();
            if bytes.saturating_add(added) > max_bytes {
                trimmed = true;
                break;
            }
            bytes += added;
            if complete {
                history.push(AgentHistoryTurn {
                    source_run_id: Some(previous),
                    messages: vec![
                        AgentMessage::User(question),
                        AgentMessage::Assistant {
                            content,
                            reasoning: String::new(),
                            calls: vec![],
                        },
                    ],
                    complete: true,
                });
            } else {
                trimmed = true;
            }
        }
        history.reverse();
        Ok((history, trimmed))
    }
}
