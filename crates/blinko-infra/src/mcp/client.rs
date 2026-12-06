//! Operator-approved remote Streamable HTTP transport; never follows redirects.
use super::repository::Server;
use blinko_core::{AppError, AppResult, domain::tools::ToolDefinition};
use reqwest::{
    Client, Response,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use url::Url;
fn invalid() -> AppError {
    AppError::InvalidInput("MCP origin is not approved or URL is invalid".into())
}
fn transport() -> AppError {
    AppError::unavailable("MCP transport", "remote protocol or connection failed")
}
#[derive(Clone, Default)]
pub struct Policy {
    pub allowed_origins: Vec<String>,
}
impl Policy {
    pub fn from_env() -> Self {
        Self {
            allowed_origins: std::env::var("BLINKO_MCP_ALLOWED_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().trim_end_matches('/').to_owned())
                .collect(),
        }
    }
    pub fn validate(&self, value: &str) -> AppResult<Url> {
        let url = Url::parse(value).map_err(|_| invalid())?;
        if value.len() > 2048
            || !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !self
                .allowed_origins
                .contains(&url.origin().ascii_serialization())
        {
            return Err(invalid());
        }
        Ok(url)
    }
    async fn client(&self, url: &Url, token: &str) -> AppResult<Client> {
        let host = url.host_str().ok_or_else(invalid)?;
        let host = host.trim_matches(['[', ']']);
        let port = url.port_or_known_default().ok_or_else(invalid)?;
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| transport())?
            .collect();
        if addresses.is_empty() || addresses.iter().any(|a| forbidden_address(a.ip())) {
            return Err(invalid());
        }
        let mut headers = HeaderMap::new();
        if !token.is_empty() {
            let mut value =
                HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| invalid())?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .default_headers(headers)
            .timeout(Duration::from_secs(15))
            .resolve_to_addrs(host, &addresses);
        // Explicitly approved loopback endpoints are local fixtures/services, not egress.
        if addresses.iter().all(|a| a.ip().is_loopback()) {
            builder = builder.no_proxy();
        }
        builder.build().map_err(|_| transport())
    }
}
fn forbidden_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_link_local()
                || v.is_unspecified()
                || v.is_multicast()
                || v.is_broadcast()
                || o[0] == 0
                || o[0] >= 224
                || o[0] == 169
                || o[0] == 100 && (64..=127).contains(&o[1])
                || o[0] == 198 && (18..=19).contains(&o[1])
                || o[0] == 192 && o[1] == 0 && o[2] == 0
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return forbidden_address(IpAddr::V4(v4));
            }
            v.is_unspecified()
                || v.is_multicast()
                || v.is_unicast_link_local()
                || v.segments()[0] == 0x2001 && v.segments()[1] == 0xdb8
        }
    }
}
pub struct Session {
    client: Client,
    url: Url,
    session: Option<String>,
    version: String,
    next_id: u64,
    token: String,
}
#[derive(Clone)]
pub struct DiscoveredTool {
    pub definition: ToolDefinition,
    pub destructive_hint: Option<bool>,
}
impl Session {
    pub async fn connect(policy: &Policy, server: &Server) -> AppResult<Self> {
        if !server.enabled {
            return Err(AppError::Forbidden("MCP server is disabled".into()));
        }
        let url = policy.validate(&server.url)?;
        let client = policy.client(&url, &server.token).await?;
        let mut s = Self {
            client,
            url,
            session: None,
            version: "2025-06-18".into(),
            next_id: 1,
            token: server.token.clone(),
        };
        let (result,session)=s.rpc("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"blinko-rust-client","version":"1.0.0"}})).await?;
        let version = result["protocolVersion"].as_str().ok_or_else(transport)?;
        if !["2024-11-05", "2025-03-26", "2025-06-18"].contains(&version) {
            return Err(transport());
        }
        s.version = version.into();
        s.session = session;
        let mut r = s
            .client
            .post(s.url.clone())
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", &s.version)
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        if let Some(id) = &s.session {
            r = r.header("mcp-session-id", id);
        }
        let response = r.send().await.map_err(|_| transport())?;
        if ![200, 202, 204].contains(&response.status().as_u16()) {
            return Err(transport());
        }
        drop(response);
        Ok(s)
    }
    async fn rpc(&mut self, method: &str, params: Value) -> AppResult<(Value, Option<String>)> {
        let id = self.next_id;
        self.next_id += 1;
        let mut r = self
            .client
            .post(self.url.clone())
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", &self.version)
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        if let Some(session) = &self.session {
            r = r.header("mcp-session-id", session);
        }
        let response = r.send().await.map_err(|_| transport())?;
        if response.status() != 200 {
            return Err(transport());
        }
        let session = response
            .headers()
            .get("mcp-session-id")
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()
            .map_err(|_| transport())?;
        if session
            .as_ref()
            .is_some_and(|s| s.len() > 256 || s.is_empty() || s.chars().any(char::is_control))
        {
            return Err(transport());
        }
        let value = response_value(response, id).await?;
        if value["jsonrpc"] != "2.0"
            || value["id"] != id
            || value.get("error").is_some()
            || !value["result"].is_object()
        {
            return Err(transport());
        }
        Ok((value["result"].clone(), session))
    }
    pub async fn tools(&mut self) -> AppResult<Vec<ToolDefinition>> {
        Ok(self
            .tools_with_metadata()
            .await?
            .into_iter()
            .map(|t| t.definition)
            .collect())
    }
    pub async fn tools_with_metadata(&mut self) -> AppResult<Vec<DiscoveredTool>> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut cursors = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for _ in 0..5 {
            let params = cursor
                .as_ref()
                .map(|c| json!({"cursor":c}))
                .unwrap_or_else(|| json!({}));
            let (r, _) = self.rpc("tools/list", params).await?;
            let list = r["tools"].as_array().ok_or_else(transport)?;
            for t in list {
                if contains_secret(t, &self.token) {
                    return Err(transport());
                }
                let name = t["name"].as_str().ok_or_else(transport)?;
                if name.is_empty()
                    || name.len() > 64
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                    || !names.insert(name.to_owned())
                    || !t["inputSchema"].is_object()
                    || t["inputSchema"]["type"] != "object"
                    || t["inputSchema"].to_string().len() > 32768
                {
                    return Err(transport());
                }
                let description = t["description"].as_str().unwrap_or("");
                if description.len() > 4096 {
                    return Err(transport());
                }
                tools.push(DiscoveredTool {
                    definition: ToolDefinition {
                        name: name.into(),
                        description: description.into(),
                        input_schema: t["inputSchema"].clone(),
                    },
                    destructive_hint: t
                        .get("annotations")
                        .and_then(|a| a.get("destructiveHint"))
                        .and_then(Value::as_bool),
                });
                if tools.len() > 64 {
                    return Err(transport());
                }
            }
            cursor = r
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match &cursor {
                None => return Ok(tools),
                Some(c) if c.len() <= 256 && cursors.insert(c.clone()) => {}
                _ => return Err(transport()),
            }
        }
        Err(transport())
    }
    pub async fn call(&mut self, name: &str, args: Value) -> AppResult<Value> {
        if !args.is_object() || args.to_string().len() > 16384 {
            return Err(AppError::InvalidInput("invalid tool arguments".into()));
        }
        let (r, _) = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await?;
        if !r["content"].is_array()
            || r.to_string().len() > 65536
            || r.get("isError").is_some_and(|value| !value.is_boolean())
        {
            return Err(transport());
        }
        if contains_secret_key(&r, &self.token) {
            return Err(transport());
        }
        let mut result = r;
        redact_value(&mut result, &self.token);
        if result.to_string().len() > 65536 {
            return Err(transport());
        }
        Ok(result)
    }
    pub async fn close(&self) {
        let Some(session) = &self.session else {
            return;
        };
        let _ = self
            .client
            .delete(self.url.clone())
            .header("mcp-session-id", session)
            .header("mcp-protocol-version", &self.version)
            .send()
            .await;
    }
}
fn secret_forms(secret: &str) -> Vec<String> {
    if secret.is_empty() {
        return Vec::new();
    }
    let mut forms = vec![secret.to_owned()];
    for _ in 0..4 {
        let encoded = serde_json::to_string(forms.last().expect("nonempty")).unwrap_or_default();
        let next = encoded
            .get(1..encoded.len().saturating_sub(1))
            .unwrap_or("")
            .to_owned();
        if next.len() > 1048576 || forms.contains(&next) {
            break;
        }
        forms.push(next);
    }
    forms.reverse();
    forms
}
pub(crate) fn contains_secret(value: &Value, secret: &str) -> bool {
    let serialized = value.to_string();
    secret_forms(secret)
        .iter()
        .any(|form| serialized.contains(form))
}
fn contains_secret_key(value: &Value, secret: &str) -> bool {
    match value {
        Value::Array(values) => values.iter().any(|v| contains_secret_key(v, secret)),
        Value::Object(values) => values.iter().any(|(key, value)| {
            secret_forms(secret).iter().any(|form| key.contains(form))
                || contains_secret_key(value, secret)
        }),
        _ => false,
    }
}
fn redact_value(value: &mut Value, secret: &str) {
    if secret.is_empty() {
        return;
    }
    match value {
        Value::String(text) => {
            for form in secret_forms(secret) {
                *text = text.replace(&form, "[redacted]");
            }
        }
        Value::Array(values) => {
            for value in values {
                redact_value(value, secret);
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                redact_value(value, secret);
            }
        }
        _ => {}
    }
}
async fn response_value(mut response: Response, id: u64) -> AppResult<Value> {
    let media = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| transport())? {
        if bytes.len() + chunk.len() > 1048576 {
            return Err(transport());
        }
        bytes.extend_from_slice(&chunk);
        if media.starts_with("text/event-stream")
            && let Some(v) = parse_sse(&bytes, id)?
        {
            return Ok(v);
        }
    }
    if media.starts_with("application/json") {
        serde_json::from_slice(&bytes).map_err(|_| transport())
    } else {
        parse_sse(&bytes, id)?.ok_or_else(transport)
    }
}
fn parse_sse(bytes: &[u8], id: u64) -> AppResult<Option<Value>> {
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() => return Ok(None),
        Err(_) => return Err(transport()),
    };
    let normalized = text.replace("\r\n", "\n");
    for event in normalized
        .split("\n\n")
        .take(normalized.matches("\n\n").count())
    {
        let data = event
            .lines()
            .filter_map(|l| {
                l.strip_prefix("data:")
                    .map(|s| s.strip_prefix(' ').unwrap_or(s))
            })
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(&data).map_err(|_| transport())?;
        if v["id"] == id {
            return Ok(Some(v));
        }
    }
    Ok(None)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redacts_credentials_in_structured_and_embedded_json_strings() {
        let secret = "private-\"token";
        let mut value = json!({"content":[{"text":json!({"credential":secret}).to_string()}],"structuredContent":{"credential":secret}});
        redact_value(&mut value, secret);
        assert!(!value.to_string().contains("private-"));
        assert!(value.to_string().contains("[redacted]"));
    }
    #[test]
    fn blocks_unapproved_origins_credentials_and_metadata() {
        let p = Policy {
            allowed_origins: vec!["https://example.com".into()],
        };
        assert!(p.validate("https://example.com/mcp").is_ok());
        for u in [
            "http://example.com/mcp",
            "https://evil.example/mcp",
            "https://user:password@example.com/mcp",
            "https://example.com/mcp?token=x",
            "file:///etc/passwd",
        ] {
            assert!(p.validate(u).is_err());
        }
        for ip in [
            "169.254.169.254",
            "169.254.170.2",
            "0.0.0.0",
            "224.0.0.1",
            "::ffff:169.254.169.254",
            "fe80::1",
        ] {
            assert!(forbidden_address(ip.parse().unwrap()));
        }
    }
    #[test]
    fn bounded_sse_accepts_split_unicode_and_multiline_messages() {
        let s = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\r\ndata: \"result\":{\"text\":\"你好\"}}\r\n\r\n";
        let bytes = s.as_bytes();
        assert!(parse_sse(&bytes[..bytes.len() - 2], 1).unwrap().is_none());
        assert_eq!(
            parse_sse(bytes, 1).unwrap().unwrap()["result"]["text"],
            "你好"
        );
    }
}
