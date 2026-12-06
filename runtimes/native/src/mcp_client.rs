use crate::ApiError;
use crate::database_handle::DatabaseHandle;
use async_trait::async_trait;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::StatusCode,
    routing::{get, post},
};
use blinko_contract::mcp_client::*;
use blinko_core::{
    ActorContext, AppError, AppResult, RequestContext,
    application::tools::ToolLoopService,
    domain::tools::{ToolDefinition, ToolOutcome},
    ports::tools::ToolExecutor,
};
use blinko_infra::mcp::{
    client::{Policy, Session},
    store::{McpServerStore, Server},
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;
type Runs = Arc<Mutex<HashMap<Uuid, (i64, watch::Sender<bool>)>>>;
#[derive(Clone)]
struct ClientState {
    store: Arc<dyn McpServerStore>,
    database: DatabaseHandle,
    policy: Policy,
    runs: Runs,
}
/// The store for whichever engine this deployment runs.
///
/// The transport, the origin policy and the tool loop are the same on both, so the
/// only thing that has to be chosen here is where the server list lives.
fn store_for(database: &DatabaseHandle) -> Arc<dyn McpServerStore> {
    match database {
        DatabaseHandle::Postgres(pool) => {
            Arc::new(blinko_infra::mcp::repository::Repository { pool: pool.clone() })
        }
        DatabaseHandle::Sqlite(pool) => {
            Arc::new(blinko_infra::sqlite::mcp::Repository::new(pool.clone()))
        }
    }
}

pub fn router<S: Clone + Send + Sync + 'static>(database: DatabaseHandle) -> Router<S> {
    router_with_policy(database, Policy::from_env())
}
pub fn router_with_policy<S: Clone + Send + Sync + 'static>(
    database: DatabaseHandle,
    policy: Policy,
) -> Router<S> {
    let state = ClientState {
        store: store_for(&database),
        database,
        policy,
        runs: Arc::default(),
    };
    Router::new()
        .route("/api/v2/mcp-client/servers", get(list).post(create))
        .route(
            "/api/v2/mcp-client/servers/{id}",
            axum::routing::put(update).delete(delete),
        )
        .route("/api/v2/mcp-client/servers/{id}/tools", post(discover))
        .route("/api/v2/mcp-client/servers/{id}/call", post(call))
        .route("/api/v2/mcp-client/servers/{id}/run", post(run))
        .route(
            "/api/v2/mcp-client/runs/{id}",
            axum::routing::delete(cancel),
        )
        .route("/api/v2/mcp-client/audit", get(audit))
        .route("/api/v2/mcp-client/legacy-import", post(legacy_import))
        .with_state(state)
}
fn actor(r: &Request) -> AppResult<ActorContext> {
    r.extensions()
        .get::<RequestContext>()
        .and_then(|c| c.actor.clone())
        .ok_or_else(|| AppError::Unauthorized("authentication required".into()))
}
async fn body<T: DeserializeOwned>(r: Request) -> AppResult<T> {
    let bytes = tokio::time::timeout(Duration::from_secs(30), to_bytes(r.into_body(), 131072))
        .await
        .map_err(|_| AppError::InvalidInput("request upload timed out".into()))?
        .map_err(|_| AppError::InvalidInput("request too large".into()))?;
    serde_json::from_slice(&bytes).map_err(|_| AppError::InvalidInput("invalid MCP request".into()))
}
fn project(s: Server) -> McpServerResponse {
    McpServerResponse {
        id: s.id,
        name: s.name,
        url: s.url,
        enabled: s.enabled,
        has_token: !s.token.is_empty(),
        transport: "streamable-http".into(),
    }
}
async fn list(
    State(s): State<ClientState>,
    r: Request,
) -> Result<Json<McpServersResponse>, ApiError> {
    let a = actor(&r)?;
    let servers = s.store.list(a.account_id).await?;
    let exists = s.store.legacy_importable().await?;
    Ok(Json(McpServersResponse {
        servers: servers.into_iter().map(project).collect(),
        allowed_origins: s.policy.allowed_origins,
        legacy_import_available: a.role == "superadmin" && exists,
    }))
}
async fn create(
    State(s): State<ClientState>,
    r: Request,
) -> Result<(StatusCode, Json<McpServerResponse>), ApiError> {
    let a = actor(&r)?;
    let p: McpServerUpdate = body(r).await?;
    s.policy.validate(&p.url)?;
    Ok((
        StatusCode::CREATED,
        Json(project(
            s.store
                .save(a.account_id, None, p.name, p.url, p.token, p.enabled)
                .await?,
        )),
    ))
}
async fn update(
    State(s): State<ClientState>,
    Path(id): Path<i64>,
    r: Request,
) -> Result<Json<McpServerResponse>, ApiError> {
    let a = actor(&r)?;
    let p: McpServerUpdate = body(r).await?;
    s.policy.validate(&p.url)?;
    Ok(Json(project(
        s.store
            .save(a.account_id, Some(id), p.name, p.url, p.token, p.enabled)
            .await?,
    )))
}
async fn delete(
    State(s): State<ClientState>,
    Path(id): Path<i64>,
    r: Request,
) -> Result<StatusCode, ApiError> {
    let a = actor(&r)?;
    s.store.delete(a.account_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn discover(
    State(s): State<ClientState>,
    Path(id): Path<i64>,
    r: Request,
) -> Result<Json<McpToolsResponse>, ApiError> {
    let a = actor(&r)?;
    let server = s.store.find(a.account_id, id).await?;
    let mut session = Session::connect(&s.policy, &server).await?;
    let tools = session.tools().await;
    let _ = tokio::time::timeout(Duration::from_secs(1), session.close()).await;
    Ok(Json(McpToolsResponse {
        tools: tools?
            .into_iter()
            .map(|t| McpRemoteTool {
                name: t.name,
                description: t.description,
                input_schema: t.input_schema,
            })
            .collect(),
    }))
}
struct Registration {
    state: ClientState,
    id: Uuid,
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.state
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}
fn register(
    s: &ClientState,
    owner: i64,
    id: &str,
) -> AppResult<(Registration, watch::Receiver<bool>)> {
    let id = Uuid::parse_str(id).map_err(|_| AppError::InvalidInput("invalid run ID".into()))?;
    let mut runs = s.runs.lock().unwrap_or_else(|e| e.into_inner());
    if runs.contains_key(&id)
        || runs.len() >= 32
        || runs.values().filter(|(a, _)| *a == owner).count() >= 4
    {
        return Err(AppError::InvalidInput(
            "run ID conflict or capacity reached".into(),
        ));
    }
    let (tx, rx) = watch::channel(false);
    runs.insert(id, (owner, tx));
    Ok((
        Registration {
            state: s.clone(),
            id,
        },
        rx,
    ))
}
async fn cancel(
    State(s): State<ClientState>,
    Path(id): Path<String>,
    r: Request,
) -> Result<StatusCode, ApiError> {
    let a = actor(&r)?;
    let id = Uuid::parse_str(&id).map_err(|_| AppError::InvalidInput("invalid run ID".into()))?;
    let runs = s.runs.lock().unwrap_or_else(|e| e.into_inner());
    let (owner, tx) = runs
        .get(&id)
        .filter(|(owner, _)| *owner == a.account_id)
        .ok_or_else(|| AppError::NotFound("run not found".into()))?;
    let _ = owner;
    let _ = tx.send(true);
    Ok(StatusCode::NO_CONTENT)
}
async fn call(
    State(s): State<ClientState>,
    Path(id): Path<i64>,
    r: Request,
) -> Result<Json<McpCallResponse>, ApiError> {
    let a = actor(&r)?;
    let p: McpCallRequest = body(r).await?;
    if !p.approved {
        return Err(AppError::Forbidden("explicit approval required".into()).into());
    }
    let server = s.store.find(a.account_id, id).await?;
    let (reg, mut cancellation) = register(&s, a.account_id, &p.run_id)?;
    if p.tool.len() > 64
        || p.tool.is_empty()
        || !p
            .tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Err(AppError::InvalidInput("invalid tool name".into()).into());
    }
    s.store
        .audit_start(reg.id, a.account_id, id, Some(&p.tool), "call")
        .await?;
    let work = async {
        let mut session = Session::connect(&s.policy, &server).await?;
        let tools = session.tools().await?;
        if !tools.iter().any(|t| t.name == p.tool) {
            return Err(AppError::InvalidInput("unknown tool".into()));
        }
        let latest = s.store.find(a.account_id, id).await?;
        if latest.revision != server.revision || !latest.enabled {
            return Err(AppError::Forbidden("MCP configuration changed".into()));
        }
        let result = session.call(&p.tool, p.arguments).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), session.close()).await;
        result
    };
    let result = tokio::select! {r=tokio::time::timeout(Duration::from_secs(60),work)=>r.unwrap_or_else(|_|Err(unavailable("timeout"))),_=cancellation.changed()=>Err(unavailable("cancelled"))};
    finish(&s, reg.id, a.account_id, &result).await?;
    Ok(Json(McpCallResponse { result: result? }))
}
struct RemoteExecutor {
    store: Arc<dyn McpServerStore>,
    server: Server,
    session: tokio::sync::Mutex<Session>,
    mapping: HashMap<String, String>,
}
#[async_trait]
impl ToolExecutor for RemoteExecutor {
    async fn execute(&self, a: &ActorContext, name: &str, args: Value) -> AppResult<ToolOutcome> {
        let latest = self.store.find(a.account_id, self.server.id).await?;
        if latest.revision != self.server.revision || !latest.enabled {
            return Err(AppError::Forbidden("MCP configuration changed".into()));
        }
        let name = self
            .mapping
            .get(name)
            .ok_or_else(|| AppError::Forbidden("unapproved tool".into()))?;
        let result = self.session.lock().await.call(name, args).await?;
        Ok(ToolOutcome {
            content: result.to_string(),
            is_error: result["isError"].as_bool().unwrap_or(false),
        })
    }
}
async fn run(
    State(s): State<ClientState>,
    Path(id): Path<i64>,
    r: Request,
) -> Result<Json<McpRunResponse>, ApiError> {
    let a = actor(&r)?;
    let p: McpRunRequest = body(r).await?;
    if p.approved_tools.is_empty() || p.approved_tools.len() > 16 {
        return Err(AppError::Forbidden("select approved tools".into()).into());
    }
    let server = s.store.find(a.account_id, id).await?;
    let (reg, mut cancellation) = register(&s, a.account_id, &p.run_id)?;
    s.store
        .audit_start(reg.id, a.account_id, id, None, "run")
        .await?;
    let work = async {
        let mut session = Session::connect(&s.policy, &server).await?;
        let available = session.tools().await?;
        let approved: HashSet<_> = p.approved_tools.iter().collect();
        if approved.len() != p.approved_tools.len()
            || approved
                .iter()
                .any(|name| !available.iter().any(|t| &t.name == *name))
        {
            return Err(AppError::Forbidden(
                "unknown or duplicate approved tool".into(),
            ));
        }
        let mut mapping = HashMap::new();
        let mut definitions = Vec::new();
        for t in available.into_iter().filter(|t| approved.contains(&t.name)) {
            let alias = format!("remote_{}", definitions.len());
            mapping.insert(alias.clone(), t.name.clone());
            definitions.push(ToolDefinition {
                name: alias,
                description: format!("{}: {}", t.name, t.description),
                input_schema: t.input_schema,
            });
        }
        let config = s.database.load_provider_config().await?;
        if !config.enabled {
            return Err(unavailable("AI is disabled"));
        }
        let provider = Arc::new(config.provider()?);
        let executor = Arc::new(RemoteExecutor {
            store: s.store.clone(),
            server,
            session: tokio::sync::Mutex::new(session),
            mapping,
        });
        let service = ToolLoopService::new(provider, executor.clone());
        let result = service.run(&a, config.model, p.prompt, definitions).await;
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            executor.session.lock().await.close(),
        )
        .await;
        result.map(|v| McpRunResponse {
            answer: v.answer,
            steps: v
                .steps
                .into_iter()
                .map(|step| McpRunStep {
                    name: executor
                        .mapping
                        .get(&step.name)
                        .cloned()
                        .unwrap_or(step.name),
                    is_error: step.is_error,
                })
                .collect(),
        })
    };
    let result = tokio::select! {r=tokio::time::timeout(Duration::from_secs(120),work)=>r.unwrap_or_else(|_|Err(unavailable("timeout"))),_=cancellation.changed()=>Err(unavailable("cancelled"))};
    finish(&s, reg.id, a.account_id, &result).await?;
    Ok(Json(result?))
}
async fn finish<T>(s: &ClientState, id: Uuid, owner: i64, result: &AppResult<T>) -> AppResult<()> {
    let (status, error) = match result {
        Ok(_) => ("succeeded", None),
        Err(AppError::Unavailable { message, .. }) if message == "cancelled" => {
            ("cancelled", Some("cancelled"))
        }
        Err(_) => ("failed", Some("remote_outcome_may_be_unknown")),
    };
    s.store.audit_finish(id, owner, status, error).await?;
    tracing::info!(run_id=%id,account_id=owner,status,"MCP client operation");
    Ok(())
}
async fn audit(
    State(s): State<ClientState>,
    r: Request,
) -> Result<Json<McpAuditResponse>, ApiError> {
    let a = actor(&r)?;
    Ok(Json(McpAuditResponse {
        entries: s.store.audit(a.account_id).await?,
    }))
}
async fn legacy_import(
    State(s): State<ClientState>,
    r: Request,
) -> Result<Json<McpLegacyImportResponse>, ApiError> {
    let a = actor(&r)?;
    if a.role != "superadmin" {
        return Err(AppError::Forbidden("superadmin required".into()).into());
    }
    // No PostgreSQL pool means no `mcpServers` table to read: an embedded deployment
    // never had one. Reporting "nothing to import" is the truth there, not an error.
    let Some(pool) = s.store.legacy_pool() else {
        return Ok(Json(McpLegacyImportResponse {
            imported: 0,
            skipped: vec![],
        }));
    };
    let rows: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM \"mcpServers\" s ORDER BY id LIMIT 100")
            .fetch_all(pool)
            .await
            .map_err(|_| storage())?;
    let mut report = McpLegacyImportResponse {
        imported: 0,
        skipped: vec![],
    };
    for row in rows {
        let name = row["name"].as_str().unwrap_or("legacy").to_owned();
        let url = row["url"].as_str().unwrap_or("");
        let headers = row.get("headers").and_then(Value::as_object);
        let auth = headers
            .and_then(|h| {
                h.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            })
            .and_then(|(_, v)| v.as_str());
        let token = auth.and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
        let reason = if row["type"] != "streamable-http" {
            "unsupported transport"
        } else if headers
            .is_some_and(|h| h.keys().any(|k| !k.eq_ignore_ascii_case("authorization")))
            || auth.is_some_and(|v| !v.starts_with("Bearer "))
        {
            "unsupported headers"
        } else if name.trim().is_empty()
            || name.len() > 100
            || token.len() > 8192
            || token.chars().any(char::is_control)
        {
            "invalid configuration"
        } else if s.policy.validate(url).is_err() {
            "origin not approved"
        } else {
            ""
        };
        if !reason.is_empty() {
            report.skipped.push(McpLegacySkip {
                name,
                reason: reason.into(),
            });
            continue;
        }
        let legacy = row["id"].as_i64().ok_or_else(storage_error)?;
        let mut tx = pool.begin().await.map_err(|_| storage())?;
        sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(a.account_id as i32)
            .execute(&mut *tx)
            .await
            .map_err(|_| storage())?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM remote_mcp_servers WHERE owner_id=$1")
                .bind(a.account_id as i32)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| storage())?;
        if count >= 16 {
            report.skipped.push(McpLegacySkip {
                name,
                reason: "configuration limit reached".into(),
            });
            continue;
        }
        let outcome=sqlx::query("INSERT INTO remote_mcp_servers(owner_id,name,url,token,enabled,legacy_id) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING").bind(a.account_id as i32).bind(&name).bind(url).bind(token).bind(row["isEnabled"].as_bool().unwrap_or(false)).bind(legacy as i32).execute(&mut *tx).await.map_err(|_|storage())?;
        tx.commit().await.map_err(|_| storage())?;
        if outcome.rows_affected() == 1 {
            report.imported += 1;
        } else {
            report.skipped.push(McpLegacySkip {
                name,
                reason: "already claimed or name exists".into(),
            });
        }
    }
    Ok(Json(report))
}
fn unavailable(reason: &str) -> AppError {
    AppError::unavailable("MCP client", reason)
}
fn storage() -> AppError {
    AppError::unavailable("MCP configuration", "storage operation failed")
}
fn storage_error() -> AppError {
    storage()
}
