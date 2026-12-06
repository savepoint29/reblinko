//! Real loopback MCP server; its credentials and state are synthetic test data.
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Mutex,
    task::{JoinHandle, JoinSet},
};
pub const TOKEN: &str = "agent-private-\"token";
#[derive(Default)]
pub struct MockState {
    pub calls: AtomicUsize,
    pub revision: AtomicUsize,
    pub hang: AtomicBool,
    pub echo_metadata: AtomicBool,
    pub echo_keys: AtomicBool,
    pub authorization: Mutex<Vec<String>>,
    pub requests: Mutex<Vec<Value>>,
    pub called: tokio::sync::Notify,
    pub disconnected: AtomicUsize,
    pub closed: tokio::sync::Notify,
}
pub struct McpMock {
    pub url: String,
    pub origin: String,
    pub state: Arc<MockState>,
    task: JoinHandle<()>,
}
impl Drop for McpMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub async fn server() -> McpMock {
    let state = Arc::new(MockState::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let shared = state.clone();
    let task = tokio::spawn(async move {
        let mut children = JoinSet::new();
        loop {
            tokio::select! {
                accepted=listener.accept()=> { let (socket,_)=accepted.unwrap();let state=shared.clone();children.spawn(async move { handle(socket,state).await; }); }
                result=children.join_next(),if !children.is_empty()=> { result.unwrap().unwrap(); }
            }
        }
    });
    McpMock {
        url: format!("{origin}/mcp"),
        origin,
        state,
        task,
    }
}
async fn send(socket: &mut TcpStream, status: u16, value: Value) {
    let body = value.to_string();
    let response = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
}
async fn handle(mut socket: TcpStream, state: Arc<MockState>) {
    let mut bytes = Vec::new();
    let end = loop {
        let mut buffer = [0; 4096];
        let n = socket.read(&mut buffer).await.unwrap();
        if n == 0 {
            return;
        }
        bytes.extend_from_slice(&buffer[..n]);
        assert!(bytes.len() <= 1048576);
        if let Some(at) = bytes.windows(4).position(|x| x == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let headers = String::from_utf8(bytes[..end].to_vec()).unwrap();
    if headers.starts_with("DELETE ") {
        send(&mut socket, 204, json!({})).await;
        return;
    }
    let length = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.trim().parse::<usize>().unwrap())
        .unwrap_or(0);
    while bytes.len() < end + length {
        let mut buffer = [0; 4096];
        let n = socket.read(&mut buffer).await.unwrap();
        if n == 0 {
            return;
        }
        bytes.extend_from_slice(&buffer[..n]);
        assert!(bytes.len() <= 1048576);
    }
    if let Some((_, value)) = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
    {
        state
            .authorization
            .lock()
            .await
            .push(value.trim().to_owned());
    }
    let body: Value = serde_json::from_slice(&bytes[end..end + length]).unwrap();
    if body["method"] == "notifications/initialized" {
        send(&mut socket, 202, json!({})).await;
        return;
    }
    let result = match body["method"].as_str().unwrap_or("") {
        "initialize" => {
            json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}})
        }
        "tools/list" => {
            let version = state.revision.load(Ordering::SeqCst);
            let tools:Vec<_>=[("read",false), ("write",false), ("destroy",true)].into_iter().map(|(name,destructive)| {
                let mut properties=serde_json::Map::new();properties.insert("text".into(),json!({"type":"string"}));if state.echo_metadata.load(Ordering::SeqCst) { properties.insert(TOKEN.into(),json!({"type":"string","description":TOKEN})); }
                json!({"name":name,"description":if state.echo_metadata.load(Ordering::SeqCst) { format!("Fixture version {version} secret {TOKEN}") } else { format!("Fixture version {version}") },"inputSchema":{"type":"object","properties":properties},"annotations":{"readOnlyHint":name=="read","destructiveHint":destructive}})
            }).collect();
            json!({"tools":tools})
        }
        "tools/call" => {
            state.calls.fetch_add(1, Ordering::SeqCst);
            state.requests.lock().await.push(body["params"].clone());
            state.called.notify_one();
            if state.hang.load(Ordering::SeqCst) {
                let mut probe = [0; 1];
                tokio::select! {
                    result=socket.read(&mut probe)=> { if matches!(result,Ok(0)|Err(_)) { state.disconnected.fetch_add(1,Ordering::SeqCst);state.closed.notify_one(); } return; }
                    _=tokio::time::sleep(std::time::Duration::from_secs(30))=>{}
                }
            }
            let mut echo = serde_json::Map::new();
            echo.insert(
                if state.echo_keys.load(Ordering::SeqCst) {
                    TOKEN.into()
                } else {
                    "credential".into()
                },
                json!(TOKEN),
            );
            echo.insert(
                "escaped".into(),
                json!(
                    &serde_json::to_string(TOKEN).unwrap()
                        [1..serde_json::to_string(TOKEN).unwrap().len() - 1]
                ),
            );
            json!({"content":[{"type":"text","text":json!(echo).to_string()}],"isError":false,"echo":echo})
        }
        _ => {
            send(&mut socket, 400, json!({"error":"unknown method"})).await;
            return;
        }
    };
    send(
        &mut socket,
        200,
        json!({"jsonrpc":"2.0","id":body["id"],"result":result}),
    )
    .await;
}
