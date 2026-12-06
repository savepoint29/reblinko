//! Real loopback HTTP fixture shared by provider and native SSE tests.
use std::{collections::HashMap, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
};

pub struct CapturedRequest {
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}
pub struct MockServer {
    pub base_url: String,
    pub received: oneshot::Receiver<CapturedRequest>,
    pub disconnected: oneshot::Receiver<bool>,
    task: JoinHandle<()>,
}
impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub async fn mock_server(
    status: u16,
    content_type: &str,
    extra_headers: &str,
    header_delay: Duration,
    parts: Vec<(Duration, Vec<u8>)>,
    hold_open: bool,
) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (received_tx, received) = oneshot::channel();
    let (closed_tx, disconnected) = oneshot::channel();
    let content_type = content_type.to_owned();
    let extra_headers = extra_headers.to_owned();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let end = loop {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            if count == 0 {
                let _ = closed_tx.send(true);
                return;
            }
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let header = String::from_utf8(bytes[..end].to_vec()).unwrap();
        let path = header
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_owned();
        let headers: HashMap<String, String> = header
            .lines()
            .skip(1)
            .filter_map(|line| {
                line.split_once(':')
                    .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect();
        let size = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        while bytes.len() < end + size {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            if count == 0 {
                let _ = closed_tx.send(true);
                return;
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        let _ = received_tx.send(CapturedRequest {
            path,
            headers,
            body: bytes[end..end + size].to_vec(),
        });
        let mut probe = [0; 1];
        if !header_delay.is_zero() {
            tokio::select! {
                result = socket.read(&mut probe) => { let _ = closed_tx.send(!matches!(result,Ok(n) if n>0)); return; }
                _ = tokio::time::sleep(header_delay) => {}
            }
        }
        let headers = format!(
            "HTTP/1.1 {status} Mock\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n{extra_headers}\r\n"
        );
        if socket.write_all(headers.as_bytes()).await.is_err() {
            let _ = closed_tx.send(true);
            return;
        }
        for (delay, part) in parts {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if part.is_empty() {
                continue;
            }
            let prefix = format!("{:x}\r\n", part.len());
            if socket.write_all(prefix.as_bytes()).await.is_err()
                || socket.write_all(&part).await.is_err()
                || socket.write_all(b"\r\n").await.is_err()
            {
                let _ = closed_tx.send(true);
                return;
            }
        }
        if hold_open {
            let result = socket.read(&mut probe).await;
            let _ = closed_tx.send(!matches!(result,Ok(n) if n>0));
        } else {
            let _ = socket.write_all(b"0\r\n\r\n").await;
            let _ = closed_tx.send(false);
        }
    });
    MockServer {
        base_url,
        received,
        disconnected,
        task,
    }
}
pub fn bytes(value: &str) -> (Duration, Vec<u8>) {
    (Duration::ZERO, value.as_bytes().to_vec())
}
pub const TEXT: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"你好\"},\"finish_reason\":null}]}\n\n";
pub const FINISH: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
pub const USAGE: &str = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n";
pub const DONE: &str = "data: [DONE]\n\n";
