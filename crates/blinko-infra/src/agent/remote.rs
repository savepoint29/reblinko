//! Owner-bound MCP snapshots. A dispatched remote call is never retried.
use super::{
    PostgresAgentRepository,
    journal::{finish_step_on, reserve_step_on, step_on},
};
use crate::{
    conversations::{
        repository::{conflict, db, missing},
        runs::{begin_bounded, lock},
    },
    mcp::{
        client::{DiscoveredTool, Policy, Session, contains_secret},
        repository::Repository,
    },
};
use blinko_core::{
    ActorContext, AppError, AppResult,
    domain::{
        agent::{AgentToolCall, AgentToolDefinition, ToolEffect, ToolSource},
        agent_execution::*,
        conversations::RunLease,
    },
};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use tokio::time::timeout;
pub struct AgentRemoteTools {
    pool: PgPool,
    policy: Policy,
}
fn fingerprint(tool: &DiscoveredTool) -> String {
    let value = serde_json::json!({"name":tool.definition.name,"description":tool.definition.description,"schema":tool.definition.input_schema,"destructive_hint":tool.destructive_hint});
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}
fn known_failure() -> AgentToolOutcome {
    AgentToolOutcome {
        content: "Remote tool could not be prepared: connection, permission or definition changed"
            .into(),
        is_error: true,
        certainty: OutcomeCertainty::Known,
        source_note_ids: vec![],
    }
}
fn unknown() -> AgentToolOutcome {
    AgentToolOutcome {
        content: "Remote outcome is unknown; do not retry automatically".into(),
        is_error: true,
        certainty: OutcomeCertainty::Unknown,
        source_note_ids: vec![],
    }
}
impl AgentRemoteTools {
    pub fn new(pool: PgPool, policy: Policy) -> Self {
        Self { pool, policy }
    }
    pub async fn discover(
        &self,
        owner: i64,
        server_id: i64,
    ) -> AppResult<Vec<AgentToolDefinition>> {
        timeout(Duration::from_secs(15),async {
            let server=Repository { pool:self.pool.clone() }.find(owner,server_id).await?;
            if contains_secret(&serde_json::json!({"name":server.name,"url":server.url}), &server.token) { return Err(conflict()); }
            let mut session=Session::connect(&self.policy,&server).await?;
            let found=session.tools_with_metadata().await?;
            let _=timeout(Duration::from_secs(1),session.close()).await;
            let definitions:Vec<_>=found.into_iter().filter(|t|t.destructive_hint!=Some(true)).enumerate().map(|(index,tool)| {
                let fingerprint=fingerprint(&tool);
                AgentToolDefinition { alias:format!("remote_{index}"),name:tool.definition.name,description:tool.definition.description,input_schema:tool.definition.input_schema,effect:ToolEffect::ConfirmRemote,source:ToolSource::Remote { server_id,revision:server.revision,fingerprint,server_name:server.name.clone(),server_url:server.url.clone() } }
            }).collect();
            let mut tx=begin_bounded(&self.pool).await?;
            let current:Option<i64>=sqlx::query_scalar("SELECT revision FROM remote_mcp_servers WHERE id=$1 AND owner_id=$2 AND enabled FOR SHARE").bind(server_id).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
            if current!=Some(server.revision) { return Err(conflict()); }
            sqlx::query("DELETE FROM ai_agent_tool_catalog WHERE owner_id=$1 AND server_id=$2").bind(owner).bind(server_id).execute(&mut *tx).await.map_err(db)?;
            for definition in &definitions {
                let ToolSource::Remote { fingerprint,.. }=&definition.source else { return Err(conflict()); };
                sqlx::query("INSERT INTO ai_agent_tool_catalog(owner_id,server_id,revision,name,fingerprint,definition) VALUES($1,$2,$3,$4,$5,$6)").bind(owner).bind(server_id).bind(server.revision).bind(&definition.name).bind(fingerprint).bind(serde_json::to_value(definition).map_err(db)?).execute(&mut *tx).await.map_err(db)?;
            }
            tx.commit().await.map_err(db)?;
            Ok(definitions)
        }).await.map_err(|_|AppError::unavailable("MCP discovery","request timed out"))?
    }
    pub async fn snapshot_on(
        connection: &mut PgConnection,
        owner: i64,
        selection: &AgentToolSelection,
    ) -> AppResult<Vec<AgentToolDefinition>> {
        super::repository::load_tools_on(connection, owner, selection).await
    }
    pub async fn prepare_call(
        &self,
        actor: &ActorContext,
        definition: &AgentToolDefinition,
        call: &AgentToolCall,
    ) -> AppResult<PreparedAgentCall> {
        let ToolSource::Remote {
            server_id,
            revision,
            fingerprint,
            ..
        } = &definition.source
        else {
            return Err(conflict());
        };
        if definition.effect != ToolEffect::ConfirmRemote
            || definition.alias != call.name
            || !call.arguments.is_object()
            || call.arguments.to_string().len() > 16384
        {
            return Err(conflict());
        }
        let selection = normalize_tool_selection(AgentToolSelection {
            builtin: vec![],
            remote: vec![AgentRemoteToolRef {
                server_id: *server_id,
                revision: *revision,
                name: definition.name.clone(),
                fingerprint: fingerprint.clone(),
            }],
        })?;
        let mut tx = begin_bounded(&self.pool).await?;
        let mut loaded = Self::snapshot_on(&mut tx, actor.account_id, &selection)
            .await?
            .into_iter()
            .next()
            .ok_or_else(missing)?;
        loaded.alias = definition.alias.clone();
        if &loaded != definition {
            return Err(conflict());
        }
        tx.commit().await.map_err(db)?;
        Ok(PreparedAgentCall {
            call: call.clone(),
            definition: definition.clone(),
            target_snapshot: None,
        })
    }
    pub async fn execute(
        &self,
        actor: &ActorContext,
        lease: &RunLease,
        requested: &AgentStep,
    ) -> AppResult<AgentStep> {
        let repo = PostgresAgentRepository::new(self.pool.clone());
        let step = repo
            .steps(actor.account_id, lease.run_id)
            .await?
            .into_iter()
            .find(|s| s.id == requested.id)
            .ok_or_else(missing)?;
        if !matches!(step.source, ToolSource::Remote { .. })
            || step.effect != ToolEffect::ConfirmRemote
        {
            return Err(conflict());
        }
        if matches!(
            step.state,
            AgentStepState::Succeeded
                | AgentStepState::Failed
                | AgentStepState::Denied
                | AgentStepState::OutcomeUnknown
                | AgentStepState::Cancelled
        ) {
            return Ok(step);
        }
        if step.state != AgentStepState::Approved || step.version != requested.version {
            return Err(conflict());
        }
        let mut dispatched = false;
        let execution = timeout(
            Duration::from_secs(15),
            self.call_once(actor, lease, &step, &mut dispatched),
        )
        .await;
        let result = match execution {
            Ok(Ok(result)) => result,
            _ if dispatched => unknown(),
            _ => known_failure(),
        };
        if dispatched {
            repo.finish_step(lease, step.id, result).await
        } else {
            let mut tx = begin_bounded(&self.pool).await?;
            lock(&mut tx, lease).await?;
            let current = step_on(&mut tx, lease.run_id, step.id).await?;
            if current.state != AgentStepState::Approved || current.version != step.version {
                return Err(conflict());
            }
            let updated = finish_step_on(&mut tx, &current, &result).await?;
            tx.commit().await.map_err(db)?;
            Ok(updated)
        }
    }
    async fn call_once(
        &self,
        actor: &ActorContext,
        lease: &RunLease,
        step: &AgentStep,
        dispatched: &mut bool,
    ) -> AppResult<AgentToolOutcome> {
        let ToolSource::Remote {
            server_id,
            revision,
            fingerprint: expected,
            ..
        } = &step.source
        else {
            return Err(conflict());
        };
        let server = Repository {
            pool: self.pool.clone(),
        }
        .find(actor.account_id, *server_id)
        .await?;
        if server.revision != *revision || !server.enabled {
            return Err(conflict());
        }
        let mut session = Session::connect(&self.policy, &server).await?;
        let current = session.tools_with_metadata().await?;
        let definition = current
            .iter()
            .find(|tool| tool.definition.name == step.name && tool.destructive_hint != Some(true))
            .ok_or_else(conflict)?;
        if fingerprint(definition) != *expected {
            return Err(conflict());
        }
        let mut tx = begin_bounded(&self.pool).await?;
        reserve_step_on(&mut tx, lease, step.id, step.version).await?;
        let live:Option<i64>=sqlx::query_scalar("SELECT revision FROM remote_mcp_servers WHERE id=$1 AND owner_id=$2 AND enabled FOR SHARE").bind(server_id).bind(actor.account_id).fetch_optional(&mut *tx).await.map_err(db)?;
        if live != Some(*revision) {
            return Err(conflict());
        }
        tx.commit().await.map_err(db)?;
        *dispatched = true;
        let response = session.call(&step.name, step.arguments.clone()).await;
        let _ = timeout(Duration::from_secs(1), session.close()).await;
        let response = response?;
        let is_error = response
            .get("isError")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        Ok(AgentToolOutcome {
            content: response.to_string(),
            is_error,
            certainty: OutcomeCertainty::Known,
            source_note_ids: vec![],
        })
    }
}
