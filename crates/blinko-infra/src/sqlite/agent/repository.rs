use crate::sqlite::conversations::{
    SqliteConversationRepository,
    admission::{ConversationScope, RunAdmissionInput, admit_run_on},
    repository::{db, missing},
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
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;
#[derive(Clone)]
pub struct SqliteAgentRepository {
    pub pool: SqlitePool,
    pub conversations: SqliteConversationRepository,
}
impl SqliteAgentRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            conversations: SqliteConversationRepository::with_scope(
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
        if v2
            && input
                .timezone
                .as_ref()
                .is_none_or(|t| t.parse::<chrono_tz::Tz>().is_err())
        {
            return Err(AppError::InvalidInput("Unknown IANA timezone".into()));
        }
        let result = admit_run_on(&mut tx, owner, conversation_id, &admission).await?;
        if result.created {
            let tools = load_tools_on(&mut tx, owner, &input.tools).await?;
            sqlx::query("INSERT INTO ai_agent_runs(run_id,tools,capabilities_version,timezone) VALUES(?1,?2,?3,?4)")
                .bind(result.run.id.to_string())
                .bind(sqlx::types::Json(tools))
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
        let DetailsRow { phase, tools, rounds, calls, version, timezone, server, created, text, reasoning } = sqlx::query_as::<_, DetailsRow>("SELECT a.phase,a.tools,a.model_rounds AS rounds,a.tool_calls AS calls,a.capabilities_version AS version,a.timezone,a.server_time AS server,r.created_at AS created,length(CAST(m.content AS BLOB)) AS text,length(CAST(m.reasoning AS BLOB)) AS reasoning FROM ai_agent_runs a JOIN ai_runs r ON r.id=a.run_id JOIN ai_messages m ON m.id=r.assistant_message_id WHERE a.run_id=?1 AND r.account_id=?2").bind(id.to_string()).bind(owner).fetch_optional(&self.pool).await.map_err(db)?.ok_or_else(missing)?;
        Ok(AgentRunDetails {
            capabilities_version: version as u8,
            timezone,
            server_time: timestamp(server)?,
            source_status: self.insight_status(owner, id).await?,
            run,
            phase: serde_json::from_value(serde_json::Value::String(phase)).map_err(db)?,
            tools: tools.0,
            counters: AgentCounters {
                model_rounds: rounds as u8,
                tool_calls: calls as u8,
                text_bytes: text as u64,
                reasoning_bytes: reasoning as u64,
            },
            deadline_at: timestamp(created + 300000)?,
        })
    }
    pub async fn input(&self, owner: i64, id: Uuid) -> AppResult<CreateAgentRunInput> {
        self.get_run(owner, id).await?;
        let value = sqlx::query_scalar("SELECT input FROM ai_runs WHERE id=?1 AND account_id=?2")
            .bind(id.to_string())
            .bind(owner)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        decode(value)
    }
}
pub(crate) async fn load_tools_on(
    connection: &mut SqliteConnection,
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
        let row:Option<(sqlx::types::Json<serde_json::Value>,i64)>=sqlx::query_as("SELECT c.definition,s.revision FROM ai_agent_tool_catalog c JOIN remote_mcp_servers s ON s.id=c.server_id AND s.owner_id=c.owner_id WHERE c.owner_id=?1 AND c.server_id=?2 AND c.name=?3 AND c.fingerprint=?4 AND c.revision=s.revision AND s.enabled=1").bind(owner).bind(reference.server_id).bind(&reference.name).bind(&reference.fingerprint).fetch_optional(&mut *connection).await.map_err(db)?;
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

pub(crate) fn timestamp(ms: i64) -> AppResult<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .ok_or_else(missing)
}
pub(crate) use crate::sqlite::conversations::repository::decode;
pub(crate) const STEP_JSON: &str = "json_object('id',id,'run_id',run_id,'sequence',sequence,'round',round,'call_id',call_id,'alias',alias,'name',name,'source',json(source),'effect',effect,'arguments',json(arguments),'target_snapshot',json(target_snapshot),'version',version,'state',state,'result',json(result),'error',error,'approval_expires_at',strftime('%Y-%m-%dT%H:%M:%fZ',approval_expires_at/1000.0,'unixepoch'))";
pub(crate) fn step_select() -> String {
    format!("SELECT {} FROM ai_agent_steps", STEP_JSON)
}
impl SqliteAgentRepository {
    pub async fn insight_status(&self, owner: i64, run: Uuid) -> AppResult<String> {
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ai_runs WHERE id=?1 AND account_id=?2)",
        )
        .bind(run.to_string())
        .bind(owner)
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        if !owned {
            return Err(missing());
        }
        let (unavailable,changed):(bool,bool)=sqlx::query_as("SELECT coalesce(max(n.id IS NULL),0),coalesce(max(n.revision<>s.revision),0) FROM ai_agent_insight_sources s LEFT JOIN notes n ON n.id=s.note_id AND n.\"accountId\"=?2 AND NOT n.\"isRecycle\" WHERE s.run_id=?1").bind(run.to_string()).bind(owner).fetch_one(&self.pool).await.map_err(db)?;
        Ok(if unavailable {
            "unavailable"
        } else if changed {
            "changed"
        } else {
            "valid"
        }
        .into())
    }
}
impl SqliteAgentRepository {
    pub async fn directory(&self, owner: i64) -> AppResult<Vec<AgentToolDefinition>> {
        let rows:Vec<sqlx::types::Json<AgentToolDefinition>>=sqlx::query_scalar("SELECT c.definition FROM ai_agent_tool_catalog c JOIN remote_mcp_servers s ON s.id=c.server_id AND s.owner_id=c.owner_id WHERE c.owner_id=?1 AND c.revision=s.revision AND s.enabled=1 ORDER BY c.server_id,c.name LIMIT 1024").bind(owner).fetch_all(&self.pool).await.map_err(db)?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }
    pub async fn remaining_ms(&self, owner: i64, run: Uuid) -> AppResult<u64> {
        self.get_run(owner, run).await?;
        let ms:i64=sqlx::query_scalar("SELECT max(0,created_at+300000-CAST(unixepoch('subsec')*1000 AS INTEGER)) FROM ai_runs WHERE id=?1 AND account_id=?2").bind(run.to_string()).bind(owner).fetch_one(&self.pool).await.map_err(db)?;
        Ok(ms as u64)
    }
    pub async fn approval_remaining_ms(&self, owner: i64, step: Uuid) -> AppResult<u64> {
        let ms:Option<i64>=sqlx::query_scalar("SELECT max(0,s.approval_expires_at-CAST(unixepoch('subsec')*1000 AS INTEGER)) FROM ai_agent_steps s JOIN ai_runs r ON r.id=s.run_id WHERE s.id=?1 AND r.account_id=?2 AND r.status='running'").bind(step.to_string()).bind(owner).fetch_optional(&self.pool).await.map_err(db)?;
        Ok(ms.ok_or_else(missing)? as u64)
    }
    /// Conversation history for a run, bounded by bytes.
    ///
    /// The same rules as the PostgreSQL implementation, down to the quoted-transcript
    /// format: an alias like `remote_0` only means something inside the run that used
    /// it, so past turns are passed as data, never as callable messages.
    /// A conversation's messages, with assistant answers masked when their note sources
    /// are gone.
    ///
    /// The mask matters: a summary whose source note was deleted would otherwise keep
    /// presenting itself as fact. "changed" appends a marker rather than erasing, because
    /// the answer is still what the model said at the time.
    pub async fn messages(
        &self,
        owner: i64,
        conversation: Uuid,
        cursor: Option<String>,
        limit: usize,
    ) -> AppResult<blinko_core::domain::conversations::MessagePage> {
        let mut page = self
            .conversations
            .messages(owner, conversation, cursor, limit)
            .await?;
        for message in &mut page.items {
            if message.role == "assistant" {
                let status = self.insight_status(owner, message.run_id).await?;
                if status == "unavailable" {
                    message.content = "Summary source unavailable".into();
                    message.reasoning.clear();
                    message.sources.clear();
                } else if status == "changed" {
                    message
                        .content
                        .push_str("\n\n[Historical snapshot: source notes have since changed.]");
                }
            }
        }
        Ok(page)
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
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT r.id FROM ai_runs r JOIN ai_messages u ON u.id=r.user_message_id \
             WHERE r.conversation_id=?1 AND r.account_id=?2 AND r.id<>?3 AND r.status='completed' \
             ORDER BY u.sequence DESC LIMIT 250",
        )
        .bind(current.run.conversation_id.to_string())
        .bind(owner)
        .bind(run.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;

        let mut history = Vec::new();
        let mut bytes = 0usize;
        let mut trimmed = false;
        for previous in ids {
            let previous_id = Uuid::parse_str(&previous).map_err(|_| missing())?;
            if self.insight_status(owner, previous_id).await? == "unavailable" {
                trimmed = true;
                continue;
            }
            let question: String = sqlx::query_scalar(
                "SELECT m.content FROM ai_messages m JOIN ai_runs r ON r.user_message_id=m.id \
                 WHERE r.id=?1 AND r.account_id=?2",
            )
            .bind(&previous)
            .bind(owner)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
            let responses: Vec<sqlx::types::Json<serde_json::Value>> = sqlx::query_scalar(
                "SELECT response FROM ai_agent_rounds WHERE run_id=?1 ORDER BY round",
            )
            .bind(&previous)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
            let raw_bytes = question.len()
                + responses
                    .iter()
                    .map(|r| r.0.to_string().len())
                    .sum::<usize>();
            if bytes.saturating_add(raw_bytes) > max_bytes {
                trimmed = true;
                break;
            }
            let steps = self.steps(owner, previous_id).await?;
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
                    source_run_id: Some(previous_id),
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
                // A run that stopped mid-transcript is not usable as history: it ends
                // with a tool call whose result the model never saw.
                trimmed = true;
            }
        }
        history.reverse();
        Ok((history, trimmed))
    }
    pub async fn inherit_insight_sources(
        &self,
        owner: i64,
        run: Uuid,
        previous: Uuid,
    ) -> AppResult<bool> {
        let mut tx = begin_bounded(&self.pool).await?;
        let owned:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ai_runs r JOIN ai_runs p ON p.id=?2 AND p.account_id=r.account_id AND p.conversation_id=r.conversation_id WHERE r.id=?1 AND r.account_id=?3 AND r.status='running')").bind(run.to_string()).bind(previous.to_string()).bind(owner).fetch_one(&mut *tx).await.map_err(db)?;
        if !owned {
            return Err(missing());
        }
        sqlx::query("INSERT INTO ai_agent_insight_sources(run_id,note_id,revision) SELECT ?1,note_id,revision FROM ai_agent_insight_sources WHERE run_id=?2 ON CONFLICT DO NOTHING").bind(run.to_string()).bind(previous.to_string()).execute(&mut *tx).await.map_err(db)?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM ai_agent_insight_sources WHERE run_id=?1")
                .bind(run.to_string())
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if count > 8000 {
            return Ok(false);
        }
        tx.commit().await.map_err(db)?;
        Ok(true)
    }
}

#[derive(sqlx::FromRow)]
struct DetailsRow {
    phase: String,
    tools: sqlx::types::Json<Vec<AgentToolDefinition>>,
    rounds: i64,
    calls: i64,
    version: i64,
    timezone: Option<String>,
    server: i64,
    created: i64,
    text: i64,
    reasoning: i64,
}
