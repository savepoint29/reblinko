//! Real compatible streaming provider, using queued deterministic model rounds.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};
#[derive(Default)]
pub struct ModelState {
    pub requests: Mutex<Vec<Value>>,
    pub authorization: Mutex<Vec<String>>,
    replies: Mutex<VecDeque<String>>,
    pub closed: std::sync::atomic::AtomicBool,
    pub pause_second: std::sync::atomic::AtomicBool,
    pub second_started: tokio::sync::Notify,
    pub release_second: tokio::sync::Notify,
}
// Short fragments must not postpone the run's heartbeat indefinitely.
pub async fn paced_server() -> ModelMock {
    let state = Arc::new(ModelState::default());
    let app = Router::new()
        .route("/v1/chat/completions", post(paced))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    ModelMock {
        base_url,
        state,
        task,
    }
}
struct PacedGuard(Arc<ModelState>);
impl Drop for PacedGuard {
    fn drop(&mut self) {
        self.0
            .closed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
async fn paced(
    State(state): State<Arc<ModelState>>,
    Json(body): Json<Value>,
) -> ([(&'static str, &'static str); 1], axum::body::Body) {
    state.requests.lock().await.push(body);
    let stream =
        futures_util::stream::unfold((0, PacedGuard(state)), |(index, guard)| async move {
            if index >= 60 {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let frame = format!(
                "data: {}\n\n",
                json!({"choices":[{"index":0,"delta":{"content":"x"},"finish_reason":null}]})
            );
            Some((Ok::<_, std::convert::Infallible>(frame), (index + 1, guard)))
        });
    (
        [("content-type", "text/event-stream")],
        axum::body::Body::from_stream(stream),
    )
}
pub struct ModelMock {
    pub base_url: String,
    pub state: Arc<ModelState>,
    task: JoinHandle<()>,
}
impl Drop for ModelMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub fn tools_reply(calls: Vec<Value>) -> String {
    let data = json!({"choices":[{"index":0,"delta":{"reasoning_content":"fixture reasoning","tool_calls":calls},"finish_reason":"tool_calls"}]});
    format!("data: {data}\n\ndata: [DONE]\n\n")
}
pub fn call(index: usize, name: &str, arguments: Value) -> Value {
    json!({"index":index,"id":format!("call{index}"),"type":"function","function":{"name":name,"arguments":arguments.to_string()}})
}
pub fn answer(text: &str) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":"stop"}]})
    )
}
pub async fn server(replies: Vec<String>) -> ModelMock {
    let state = Arc::new(ModelState {
        replies: Mutex::new(replies.into()),
        ..Default::default()
    });
    let app = Router::new()
        .route("/v1/chat/completions", post(handle))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    ModelMock {
        base_url,
        state,
        task,
    }
}
async fn handle(
    State(state): State<Arc<ModelState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, [(String, String); 1], String) {
    state.requests.lock().await.push(body);
    state.authorization.lock().await.push(
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .into(),
    );
    if state.pause_second.load(std::sync::atomic::Ordering::SeqCst)
        && state.requests.lock().await.len() == 2
    {
        state.second_started.notify_one();
        state.release_second.notified().await;
    }
    let next = state.replies.lock().await.pop_front();
    (
        if next.is_some() {
            StatusCode::OK
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        },
        [("content-type".into(), "text/event-stream".into())],
        next.unwrap_or_default(),
    )
}
