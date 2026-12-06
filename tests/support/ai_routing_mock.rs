//! Repeatable loopback chat/embedding fixture; never contacts a real provider.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
#[derive(Clone, Debug)]
pub struct Captured {
    pub path: String,
    pub body: Value,
    pub authorization: String,
}
pub struct Mock {
    pub base_url: String,
    pub seen: Arc<Mutex<Vec<Captured>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn receive(
    State(seen): State<Arc<Mutex<Vec<Captured>>>>,
    headers: HeaderMap,
    uri: Uri,
    Json(body): Json<Value>,
) -> Response {
    seen.lock().unwrap().push(Captured {
        path: uri.path().into(),
        body: body.clone(),
        authorization: headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .into(),
    });
    if uri.path().ends_with("/embeddings") {
        return Json(json!({"data":[{"index":0,"embedding":[1,0]}]})).into_response();
    }
    let text = format!("reply from {}", body["model"].as_str().unwrap_or("unknown"));
    let first = json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]});
    let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
    (
        [("content-type", "text/event-stream")],
        format!("data: {first}\n\ndata: {finish}\n\ndata: [DONE]\n\n"),
    )
        .into_response()
}
pub async fn model() -> Mock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/v1/chat/completions", post(receive))
        .route("/v1/embeddings", post(receive))
        .with_state(seen.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Mock {
        base_url,
        seen,
        task,
    }
}
