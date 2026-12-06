use crate::ai::OpenAiCompatibleProvider;
use async_trait::async_trait;
use blinko_core::{AppError, AppResult, domain::tools::*, ports::tools::ToolProvider};
use serde_json::{Value, json};
#[async_trait]
impl ToolProvider for OpenAiCompatibleProvider {
    async fn complete(&self, r: ToolRequest) -> AppResult<ToolRound> {
        let messages=r.messages.iter().map(|m|match m {
   ToolMessage::System(s)=>json!({"role":"system","content":s}),ToolMessage::User(s)=>json!({"role":"user","content":s}),
   ToolMessage::Assistant{content,calls}=>json!({"role":"assistant","content":content,"tool_calls":calls.iter().map(|c|json!({"id":c.id,"type":"function","function":{"name":c.name,"arguments":c.arguments.to_string()}})).collect::<Vec<_>>()}),
   ToolMessage::Result{call_id,content,..}=>json!({"role":"tool","tool_call_id":call_id,"content":content}),
  }).collect::<Vec<_>>();
        let tools=r.tools.iter().map(|t|json!({"type":"function","function":{"name":t.name,"description":t.description,"parameters":t.input_schema}})).collect::<Vec<_>>();
        let mut response=self.client.post(self.endpoint.clone()).json(&json!({"model":r.model,"messages":messages,"tools":tools,"tool_choice":"auto","stream":false,"max_tokens":1024})).send().await.map_err(|_|safe())?;
        if response.status() != 200 {
            return Err(safe());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| safe())? {
            if bytes.len() + chunk.len() > 1048576 {
                return Err(safe());
            }
            bytes.extend_from_slice(&chunk);
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| safe())?;
        let choice = v["choices"]
            .as_array()
            .filter(|c| c.len() == 1)
            .and_then(|c| c.first())
            .ok_or_else(safe)?;
        let m = &choice["message"];
        let content = m["content"].as_str().unwrap_or("").to_owned();
        let mut calls = Vec::new();
        if let Some(raw) = m.get("tool_calls") {
            let raw = raw.as_array().ok_or_else(safe)?;
            if raw.len() > 4 {
                return Err(safe());
            }
            for c in raw {
                if c["type"] != "function" {
                    return Err(safe());
                }
                calls.push(ToolCall {
                    id: c["id"].as_str().ok_or_else(safe)?.into(),
                    name: c["function"]["name"].as_str().ok_or_else(safe)?.into(),
                    arguments: serde_json::from_str(
                        c["function"]["arguments"].as_str().ok_or_else(safe)?,
                    )
                    .map_err(|_| safe())?,
                });
            }
        }
        if !["stop", "tool_calls"].contains(&choice["finish_reason"].as_str().unwrap_or("")) {
            return Err(safe());
        }
        Ok(ToolRound { content, calls })
    }
}
fn safe() -> AppError {
    AppError::unavailable("tool provider", "provider request or response failed")
}
