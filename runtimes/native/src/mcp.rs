//! Bounded, authenticated MCP Streamable HTTP adapter. Business writes use Core services.
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_contract::mcp::{
    DEFERRED_TOOLS, McpStatusResponse, PROTOCOL_VERSIONS, TOOL_NAMES, tool_definitions,
};
use blinko_core::{
    ActorContext, AppError, AppResult, RequestContext,
    application::{comments::CommentService, notes::NoteService},
    domain::{
        comment::NewComment,
        note::{NewNote, Note, NoteListQuery, NoteOrderDirection, NotePatch},
    },
};
use chrono::{Duration as Days, Utc};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;

const IDLE: Duration = Duration::from_secs(1800);
#[derive(Clone, Debug, Default)]
pub struct TokenPermissions(pub Option<Vec<String>>);
impl TokenPermissions {
    fn allows(&self, path: &str) -> bool {
        self.0.as_ref().is_none_or(|scopes| {
            scopes
                .iter()
                .any(|scope| !scope.trim().is_empty() && path.contains(scope))
        })
    }
}
#[derive(Clone)]
struct McpState {
    notes: Arc<NoteService>,
    comments: Arc<CommentService>,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    inflight: Arc<Semaphore>,
}
struct Session {
    actor: ActorContext,
    version: String,
    initialized: bool,
    touched: Instant,
}

pub fn router<S: Clone + Send + Sync + 'static>(
    notes: Arc<NoteService>,
    comments: Arc<CommentService>,
) -> Router<S> {
    let state = McpState {
        notes,
        comments,
        sessions: Arc::default(),
        inflight: Arc::new(Semaphore::new(64)),
    };
    Router::new()
        .route("/mcp", post(transport).get(transport).delete(transport))
        .route("/api/mcp", post(transport).get(transport).delete(transport))
        .route("/sse", get(legacy_unavailable))
        .route("/messages", post(legacy_unavailable))
        .route("/api/v2/mcp/status", get(status))
        .with_state(state)
}
fn identity(request: &Request) -> Option<ActorContext> {
    request
        .extensions()
        .get::<RequestContext>()
        .and_then(|context| context.actor.clone())
}
fn http_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}
fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message}})
}
fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}
fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|value| reqwest::Url::parse(value).ok())
    else {
        return false;
    };
    let Some(host) = header_text(headers, "host") else {
        return false;
    };
    let Ok(host_url) = reqwest::Url::parse(&format!("{}://{host}/", origin.scheme())) else {
        return false;
    };
    matches!(origin.scheme(), "http" | "https")
        && origin.host_str() == host_url.host_str()
        && origin.port_or_known_default() == host_url.port_or_known_default()
        && origin.username().is_empty()
        && origin.password().is_none()
        && origin.path() == "/"
        && origin.query().is_none()
        && origin.fragment().is_none()
}
async fn legacy_unavailable(request: Request) -> Response {
    if identity(&request).is_none() {
        return http_error(StatusCode::UNAUTHORIZED, "Bearer authentication required");
    }
    http_error(
        StatusCode::NOT_IMPLEMENTED,
        "Legacy SSE is not supported; use Streamable HTTP at /mcp",
    )
}
async fn status(request: Request) -> Response {
    if identity(&request).is_none() {
        return http_error(StatusCode::UNAUTHORIZED, "Bearer authentication required");
    }
    Json(McpStatusResponse {
        endpoint: "/api/mcp".into(),
        legacy_endpoint: "/mcp".into(),
        transport: "streamable-http-json".into(),
        protocol_versions: PROTOCOL_VERSIONS.iter().map(|v| (*v).into()).collect(),
        tools: TOOL_NAMES.iter().map(|v| (*v).into()).collect(),
        deferred_tools: DEFERRED_TOOLS.iter().map(|v| (*v).into()).collect(),
        legacy_sse_supported: false,
        authentication: "Bearer; own-account tools; token permissions checked per call".into(),
        idle_timeout_seconds: 1800,
    })
    .into_response()
}

async fn transport(State(state): State<McpState>, request: Request) -> Response {
    let Some(actor) = identity(&request) else {
        return http_error(StatusCode::UNAUTHORIZED, "Bearer authentication required");
    };
    if !origin_allowed(request.headers()) {
        return http_error(StatusCode::FORBIDDEN, "Origin is not allowed");
    }
    let Ok(_permit) = state.inflight.try_acquire() else {
        return http_error(StatusCode::TOO_MANY_REQUESTS, "MCP capacity reached");
    };
    let method = request.method().clone();
    let session_id = header_text(request.headers(), "mcp-session-id").map(str::to_owned);
    let version = header_text(request.headers(), "mcp-protocol-version").map(str::to_owned);
    let mut initialized = false;
    if let Some(id) = &session_id {
        let mut sessions = state.sessions.lock().await;
        sessions.retain(|_, session| session.touched.elapsed() < IDLE);
        let Some(session) = sessions.get_mut(id) else {
            return http_error(StatusCode::NOT_FOUND, "MCP session expired or unknown");
        };
        if session.actor != actor {
            return http_error(
                StatusCode::FORBIDDEN,
                "MCP session belongs to another identity",
            );
        }
        // The spec uses 2024-11-05 as fallback when the version header is absent.
        if version.as_deref().unwrap_or("2024-11-05") != session.version {
            return http_error(
                StatusCode::BAD_REQUEST,
                "MCP protocol version does not match session",
            );
        }
        session.touched = Instant::now();
        initialized = session.initialized;
        if method == "DELETE" {
            sessions.remove(id);
            return StatusCode::NO_CONTENT.into_response();
        }
    } else if method != "POST" {
        let mut response = http_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Initialize with POST; server SSE is not supported",
        );
        response
            .headers_mut()
            .insert(header::ALLOW, "POST".parse().unwrap());
        return response;
    }
    if method == "GET" {
        let mut response = http_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Server initiated SSE is not supported",
        );
        response
            .headers_mut()
            .insert(header::ALLOW, "POST, DELETE".parse().unwrap());
        return response;
    }
    let content_type = header_text(request.headers(), "content-type")
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if content_type != "application/json" {
        return http_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        );
    }
    let accept = header_text(request.headers(), "accept").unwrap_or("");
    let accepts = |expected: &str| {
        accept
            .split(',')
            .any(|item| item.trim().split(';').next() == Some(expected))
    };
    if !accepts("application/json") || !accepts("text/event-stream") {
        return http_error(
            StatusCode::NOT_ACCEPTABLE,
            "Accept must include application/json and text/event-stream",
        );
    }
    let permissions = request
        .extensions()
        .get::<TokenPermissions>()
        .cloned()
        .unwrap_or_else(|| TokenPermissions(Some(vec![])));
    let request_id = request
        .extensions()
        .get::<RequestContext>()
        .map(|context| context.request_id);
    let bytes = match tokio::time::timeout(
        Duration::from_secs(30),
        to_bytes(request.into_body(), 262_144),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Err(_) => return http_error(StatusCode::REQUEST_TIMEOUT, "MCP request body timed out"),
        Ok(Err(_)) => {
            return http_error(StatusCode::PAYLOAD_TOO_LARGE, "MCP request exceeds 256 KiB");
        }
    };
    let rpc: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(rpc_error(Value::Null, -32700, "Parse error")),
            )
                .into_response();
        }
    };
    let id = rpc.get("id").cloned();
    if !rpc.is_object()
        || rpc["jsonrpc"] != "2.0"
        || !rpc["method"].is_string()
        || id
            .as_ref()
            .is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64()))
        || rpc.get("params").is_some_and(|params| !params.is_object())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(rpc_error(
                Value::Null,
                -32600,
                "Invalid Request; batches are unsupported",
            )),
        )
            .into_response();
    }
    let rpc_method = rpc["method"].as_str().unwrap();
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));
    if session_id.is_none() {
        if rpc_method != "initialize" || id.is_none() {
            return http_error(StatusCode::BAD_REQUEST, "First request must be initialize");
        }
        let Some(requested) = params["protocolVersion"].as_str() else {
            return Json(rpc_error(
                id.unwrap(),
                -32602,
                "protocolVersion is required",
            ))
            .into_response();
        };
        if !params["capabilities"].is_object()
            || !params["clientInfo"]["name"].is_string()
            || !params["clientInfo"]["version"].is_string()
        {
            return Json(rpc_error(
                id.unwrap(),
                -32602,
                "capabilities and clientInfo are required",
            ))
            .into_response();
        }
        let negotiated = if PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            "2025-06-18"
        };
        let mut sessions = state.sessions.lock().await;
        sessions.retain(|_, session| session.touched.elapsed() < IDLE);
        if sessions.len() >= 1024
            || sessions
                .values()
                .filter(|session| session.actor.account_id == actor.account_id)
                .count()
                >= 16
        {
            return http_error(
                StatusCode::TOO_MANY_REQUESTS,
                "MCP session capacity reached",
            );
        }
        let new_id = Uuid::new_v4().to_string();
        sessions.insert(
            new_id.clone(),
            Session {
                actor,
                version: negotiated.into(),
                initialized: false,
                touched: Instant::now(),
            },
        );
        let mut response = rpc_result(
            id.unwrap(),
            json!({"protocolVersion":negotiated,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"blinko-mcp-server","version":"1.0.0"},"instructions":"Tools access your own account. deleteBlinko recycles notes. Legacy SSE, AI search and remote MCP clients are unavailable."}),
        );
        response
            .headers_mut()
            .insert("mcp-session-id", new_id.parse().unwrap());
        response.headers_mut().insert(
            "access-control-expose-headers",
            "Mcp-Session-Id".parse().unwrap(),
        );
        return response;
    }
    if id.is_none() {
        if rpc_method == "notifications/initialized"
            && let Some(session) = state
                .sessions
                .lock()
                .await
                .get_mut(session_id.as_ref().unwrap())
        {
            session.initialized = true;
        }
        return StatusCode::ACCEPTED.into_response();
    }
    let id = id.unwrap();
    if rpc_method == "ping" {
        return rpc_result(id, json!({}));
    }
    if !initialized {
        return Json(rpc_error(
            id,
            -32000,
            "Send notifications/initialized before calling tools",
        ))
        .into_response();
    }
    match rpc_method {
        "tools/list" => {
            if params.get("cursor").is_some() {
                return Json(rpc_error(
                    id,
                    -32602,
                    "This server has no paginated tool list",
                ))
                .into_response();
            }
            rpc_result(
                id,
                json!({"tools":tool_definitions().into_iter().filter(|tool| permissions.allows(tool_path(tool["name"].as_str().unwrap_or("")))).collect::<Vec<_>>()}),
            )
        }
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Json(rpc_error(id, -32602, "Tool name is required")).into_response();
            };
            if !TOOL_NAMES.contains(&name) {
                return Json(rpc_error(id, -32602, "Unknown or deferred tool")).into_response();
            }
            let path = tool_path(name);
            let result = if !permissions.allows(path) {
                Err(AppError::Forbidden(
                    "token permissions deny this tool".into(),
                ))
            } else {
                tokio::time::timeout(
                    Duration::from_secs(30),
                    execute(
                        &state,
                        actor.account_id,
                        name,
                        params
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({})),
                    ),
                )
                .await
                .unwrap_or_else(|_| Err(AppError::unavailable("MCP", "tool timed out")))
            };
            tracing::info!(
                ?request_id,
                account_id = actor.account_id,
                tool = name,
                success = result.is_ok(),
                "MCP tool invocation"
            );
            let output = match result {
                Ok(value) => {
                    let mut output = json!({"content":[{"type":"text","text":value.to_string()}],"isError":false});
                    if value.is_object() {
                        output["structuredContent"] = value;
                    }
                    output
                }
                Err(error) => {
                    json!({"content":[{"type":"text","text":safe_error(&error)}],"isError":true})
                }
            };
            rpc_result(id, output)
        }
        _ => Json(rpc_error(id, -32601, "Method not found")).into_response(),
    }
}
fn tool_path(name: &str) -> &str {
    match name {
        "searchBlinko" => "notes.list",
        "deleteBlinko" => "notes.trashMany",
        "createComment" => "comments.create",
        _ => "notes.upsert",
    }
}
fn safe_error(error: &AppError) -> &'static str {
    match error {
        AppError::NotFound(_) => "Note not found in your account",
        AppError::Forbidden(_) | AppError::Unauthorized(_) => "Permission denied",
        AppError::InvalidInput(_) => {
            "Invalid tool arguments or unsupported option; consult the tool schema"
        }
        _ => "Tool is temporarily unavailable",
    }
}
fn args<T: DeserializeOwned>(value: Value) -> AppResult<T> {
    serde_json::from_value(value)
        .map_err(|_| AppError::InvalidInput("invalid tool arguments".into()))
}
fn validate_content(content: &str) -> AppResult<()> {
    if content.trim().is_empty() || content.chars().count() > 32768 {
        return Err(AppError::InvalidInput("invalid content length".into()));
    }
    Ok(())
}
fn note_id(id: i64) -> AppResult<i64> {
    if id <= 0 || id > i64::from(i32::MAX) {
        return Err(AppError::InvalidInput("invalid note ID".into()));
    }
    Ok(id)
}
fn note_type(kind: Option<&str>) -> i32 {
    match kind.unwrap_or("blinko").to_lowercase().as_str() {
        "note" | "1" => 1,
        "todo" | "2" => 2,
        _ => 0,
    }
}
fn project(note: &Note) -> Value {
    json!({"id":note.id,"type":note.note_type,"content":note.content,"isArchived":note.is_archived,"isRecycle":note.is_recycle,"isTop":note.is_top,"isShare":note.is_share,
        "createdAt":chrono::DateTime::from_timestamp_millis(note.created_at_millis).map(|date| date.to_rfc3339()),
        "updatedAt":chrono::DateTime::from_timestamp_millis(note.updated_at_millis).map(|date| date.to_rfc3339())})
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WriteArgs {
    content: String,
    #[serde(default, rename = "type")]
    kind: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateArgs {
    id: i64,
    content: String,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    is_archived: Option<bool>,
    #[serde(default)]
    is_top: Option<bool>,
    #[serde(default)]
    is_share: Option<bool>,
    #[serde(default)]
    is_recycle: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    ids: Vec<i64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommentArgs {
    content: String,
    note_id: i64,
    #[serde(default)]
    guest_name: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchArgs {
    #[serde(default)]
    search_text: String,
    #[serde(default = "one")]
    page: u32,
    #[serde(default = "thirty")]
    size: u32,
    #[serde(default = "desc")]
    order_by: String,
    #[serde(default = "all_types", rename = "type")]
    kind: i32,
    #[serde(default = "archived")]
    is_archived: Option<bool>,
    #[serde(default)]
    is_recycle: bool,
    #[serde(default)]
    without_tag: bool,
    #[serde(default)]
    with_file: bool,
    #[serde(default)]
    with_link: bool,
    #[serde(default)]
    has_todo: bool,
    #[serde(default)]
    is_use_ai_query: bool,
    #[serde(default)]
    days: Option<i64>,
}
fn one() -> u32 {
    1
}
fn thirty() -> u32 {
    30
}
fn desc() -> String {
    "desc".into()
}
fn all_types() -> i32 {
    -1
}
fn archived() -> Option<bool> {
    Some(false)
}
async fn execute(state: &McpState, account: i64, name: &str, arguments: Value) -> AppResult<Value> {
    match name {
        "upsertBlinko" => {
            let a: WriteArgs = args(arguments)?;
            validate_content(&a.content)?;
            Ok(project(
                &state
                    .notes
                    .create(
                        account,
                        &NewNote {
                            content: a.content,
                            note_type: note_type(a.kind.as_deref()),
                            ..NewNote::default()
                        },
                    )
                    .await?,
            ))
        }
        "updateBlinko" => {
            let a: UpdateArgs = args(arguments)?;
            validate_content(&a.content)?;
            note_id(a.id)?;
            // Frozen 1.8.8 accepts but does not pass these flags to notes.upsert.
            let _ignored_flags = (a.is_archived, a.is_top, a.is_share, a.is_recycle);
            Ok(project(
                &state
                    .notes
                    .update(
                        account,
                        a.id,
                        &NotePatch {
                            content: Some(a.content),
                            note_type: Some(note_type(a.kind.as_deref())),
                            ..NotePatch::default()
                        },
                    )
                    .await?,
            ))
        }
        "deleteBlinko" => {
            let a: DeleteArgs = args(arguments)?;
            state.notes.trash_many(account, &a.ids).await?;
            Ok(json!(true))
        }
        "createComment" => {
            let a: CommentArgs = args(arguments)?;
            validate_content(&a.content)?;
            note_id(a.note_id)?;
            if a.guest_name
                .as_ref()
                .is_some_and(|name| name.chars().count() > 200)
            {
                return Err(AppError::InvalidInput("invalid guest name".into()));
            }
            state.notes.detail(account, a.note_id).await?;
            state
                .comments
                .create(
                    Some(account),
                    &NewComment {
                        content: a.content,
                        note_id: a.note_id,
                        parent_id: None,
                        guest_name: Some(a.guest_name.unwrap_or_else(|| "Blinko AI".into())),
                        guest_ip: None,
                        guest_ua: None,
                    },
                )
                .await?;
            Ok(json!({"success":true,"message":"Comment created successfully"}))
        }
        "searchBlinko" => {
            let a: SearchArgs = args(arguments)?;
            if a.is_use_ai_query
                || a.page == 0
                || a.page > 1_000_000
                || a.size == 0
                || a.size > 100
                || ![-1, 0, 1, 2].contains(&a.kind)
                || !["asc", "desc"].contains(&a.order_by.as_str())
                || a.search_text.chars().count() > 4096
                || a.days.is_some_and(|d| !(1..=36500).contains(&d))
            {
                return Err(AppError::InvalidInput(
                    "invalid search or unsupported AI query".into(),
                ));
            }
            let (start_date, end_date) = match a.days {
                Some(days) => {
                    let today = Utc::now()
                        .date_naive()
                        .and_hms_opt(0, 0, 0)
                        .unwrap()
                        .and_utc();
                    (
                        Some((today - Days::days(days)).to_rfc3339()),
                        Some((today + Days::days(1) - Days::milliseconds(1)).to_rfc3339()),
                    )
                }
                None => (None, None),
            };
            let query = NoteListQuery {
                page: a.page,
                size: a.size,
                note_type: (a.kind != -1).then_some(a.kind),
                is_archived: a.is_archived,
                is_recycle: a.is_recycle,
                search_text: Some(a.search_text),
                without_tag: a.without_tag,
                with_file: a.with_file,
                with_link: a.with_link,
                has_todo: a.has_todo,
                start_date: start_date.clone(),
                end_date: end_date.clone(),
                direction: if a.order_by == "asc" {
                    NoteOrderDirection::Asc
                } else {
                    NoteOrderDirection::Desc
                },
                ..NoteListQuery::default()
            };
            let notes = state.notes.list(account, &query).await?;
            let mut result = json!({"success":true,"notes":notes.iter().map(project).collect::<Vec<_>>(),"message":format!("Found {} notes matching your search criteria",notes.len())});
            if let Some(start) = start_date {
                result["dateRange"] = json!({"start":start,"end":end_date});
            }
            Ok(result)
        }
        _ => Err(AppError::InvalidInput("unsupported tool".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Extension, body::Body, http::Request as HttpRequest};
    use blinko_infra::{comments::PostgresCommentRepository, notes::PostgresNoteRepository};
    use http_body_util::BodyExt;
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    fn state() -> McpState {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgresql://unused@127.0.0.1:1/unused")
            .unwrap();
        McpState {
            notes: Arc::new(NoteService::new(Arc::new(PostgresNoteRepository::new(
                pool.clone(),
            )))),
            comments: Arc::new(CommentService::new(Arc::new(
                PostgresCommentRepository::new(pool),
            ))),
            sessions: Arc::default(),
            inflight: Arc::new(Semaphore::new(64)),
        }
    }
    fn app(state: McpState, context: RequestContext) -> Router {
        Router::new()
            .route("/mcp", post(transport).get(transport).delete(transport))
            .with_state(state)
            .layer(Extension(context))
            .layer(Extension(TokenPermissions(None)))
    }
    fn actor() -> RequestContext {
        RequestContext::authenticated(Uuid::nil(), 1, "user")
    }
    async fn send(
        app: &Router,
        method: &str,
        body: Value,
        session: Option<&str>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut req = HttpRequest::builder()
            .method(method)
            .uri("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18");
        if let Some(s) = session {
            req = req.header("mcp-session-id", s);
        }
        let response = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    async fn initialize(app: &Router) -> String {
        let (status,headers,body)=send(app,"POST",json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
        headers["mcp-session-id"].to_str().unwrap().into()
    }
    #[tokio::test]
    async fn session_handshake_alias_version_and_termination() {
        let state = state();
        let app = app(state.clone(), actor());
        let id = initialize(&app).await;
        let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
        assert_eq!(
            send(&app, "POST", request.clone(), Some(&id)).await.2["error"]["code"],
            -32000
        );
        assert_eq!(
            send(
                &app,
                "POST",
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                Some(&id)
            )
            .await
            .0,
            StatusCode::ACCEPTED
        );
        let response = send(&app, "POST", request, Some(&id)).await.2;
        assert_eq!(response["result"]["tools"].as_array().unwrap().len(), 5);
        assert_eq!(
            send(&app, "GET", Value::Null, Some(&id)).await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            send(&app, "DELETE", Value::Null, Some(&id)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            send(
                &app,
                "POST",
                json!({"jsonrpc":"2.0","id":3,"method":"ping"}),
                Some(&id)
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    #[tokio::test]
    async fn session_identity_expiration_and_capacity() {
        let state = state();
        let first = app(state.clone(), actor());
        let id = initialize(&first).await;
        let second = app(
            state.clone(),
            RequestContext::authenticated(Uuid::nil(), 2, "superadmin"),
        );
        assert_eq!(
            send(
                &second,
                "POST",
                json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
                Some(&id)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        state.sessions.lock().await.get_mut(&id).unwrap().touched = Instant::now() - IDLE;
        assert_eq!(
            send(
                &first,
                "POST",
                json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
                Some(&id)
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        for _ in 0..16 {
            initialize(&first).await;
        }
        assert_eq!(send(&first,"POST",json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),None).await.0,StatusCode::TOO_MANY_REQUESTS);
    }
    #[tokio::test]
    async fn rejects_unauthorized_requests_before_protocol_or_database() {
        let app = app(state(), RequestContext::anonymous(Uuid::nil()));
        for method in ["POST", "GET", "DELETE"] {
            assert_eq!(
                send(&app, method, json!({}), None).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
    }
    #[tokio::test]
    async fn invalid_json_rpc_and_unknown_methods_are_bounded() {
        let app = app(state(), actor());
        let id = initialize(&app).await;
        send(
            &app,
            "POST",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            Some(&id),
        )
        .await;
        for invalid in [
            json!([]),
            json!({"jsonrpc":"1.0","id":2,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":null,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":2,"method":"ping","params":[]}),
        ] {
            assert_eq!(
                send(&app, "POST", invalid, Some(&id)).await.2["error"]["code"],
                -32600
            );
        }
        assert_eq!(
            send(
                &app,
                "POST",
                json!({"jsonrpc":"2.0","id":2,"method":"resources/list"}),
                Some(&id)
            )
            .await
            .2["error"]["code"],
            -32601
        );
        assert_eq!(
            send(
                &app,
                "POST",
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"webSearch"}}),
                Some(&id)
            )
            .await
            .2["error"]["code"],
            -32602
        );
        assert_eq!(send(&app,"POST",json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":42}}),Some(&id)).await.0,StatusCode::ACCEPTED);
    }
    #[tokio::test]
    async fn rejects_wrong_version_origin_media_accept_and_oversize() {
        let app = app(state(), actor());
        let id = initialize(&app).await;
        for (headers, status) in [
            (
                vec![
                    ("mcp-protocol-version", "2025-03-26"),
                    ("content-type", "application/json"),
                    ("accept", "application/json, text/event-stream"),
                ],
                StatusCode::BAD_REQUEST,
            ),
            (
                vec![
                    ("mcp-protocol-version", "2025-06-18"),
                    ("origin", "https://evil.example"),
                    ("host", "localhost"),
                    ("content-type", "application/json"),
                    ("accept", "application/json, text/event-stream"),
                ],
                StatusCode::FORBIDDEN,
            ),
            (
                vec![
                    ("mcp-protocol-version", "2025-06-18"),
                    ("content-type", "text/plain"),
                    ("accept", "application/json, text/event-stream"),
                ],
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            (
                vec![
                    ("mcp-protocol-version", "2025-06-18"),
                    ("content-type", "application/json"),
                    ("accept", "application/json"),
                ],
                StatusCode::NOT_ACCEPTABLE,
            ),
        ] {
            let mut r = HttpRequest::builder()
                .method("POST")
                .uri("/mcp")
                .header("mcp-session-id", &id);
            for (key, value) in headers {
                r = r.header(key, value);
            }
            assert_eq!(
                app.clone()
                    .oneshot(r.body(Body::from("{}")).unwrap())
                    .await
                    .unwrap()
                    .status(),
                status
            );
        }
        let request = HttpRequest::builder()
            .method("POST")
            .uri("/mcp")
            .header("mcp-session-id", &id)
            .header("mcp-protocol-version", "2025-06-18")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(Body::from("x".repeat(262145)))
            .unwrap();
        assert_eq!(
            app.oneshot(request).await.unwrap().status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
    #[test]
    fn permissions_never_gain_access_from_empty_scopes() {
        assert!(TokenPermissions(None).allows("notes.upsert"));
        for scopes in [
            vec![],
            vec!["".into()],
            vec!["  ".into()],
            vec!["notes.list".into()],
        ] {
            assert!(!TokenPermissions(Some(scopes)).allows("notes.upsert"));
        }
        assert!(TokenPermissions(Some(vec!["notes.list".into()])).allows("notes.list"));
        assert!(TokenPermissions(Some(vec!["notes".into()])).allows("notes.trashMany"));
    }
    #[tokio::test]
    async fn tool_validation_prevents_token_injection_and_unsupported_ai() {
        let state = state();
        for (tool, a) in [
            ("upsertBlinko", json!({"content":"note","token":"evil"})),
            (
                "updateBlinko",
                json!({"id":1,"content":"note","accountId":2}),
            ),
            ("searchBlinko", json!({"isUseAiQuery":true})),
            ("searchBlinko", json!({"size":101})),
            ("deleteBlinko", json!({"ids":[]})),
            ("createComment", json!({"noteId":0,"content":"note"})),
        ] {
            assert!(matches!(
                execute(&state, 1, tool, a).await,
                Err(AppError::InvalidInput(_))
            ));
        }
    }
    #[test]
    fn schema_matches_frozen_tool_subset() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../fixtures/mcp/p8-1-server.json")).unwrap();
        assert_eq!(
            serde_json::to_value(tool_definitions()).unwrap(),
            fixture["tools"]
        );
        let frozen: Value =
            serde_json::from_str(include_str!("../../../fixtures/mcp/legacy-mcp.json")).unwrap();
        // The P0 fixture's names are immutable; reserve all remaining tools.
        let encoded = frozen.to_string();
        for name in TOOL_NAMES.into_iter().chain(DEFERRED_TOOLS) {
            assert!(encoded.contains(name));
        }
    }
}
