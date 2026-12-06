//! MCP tool definitions and safe management contract (not a REST wrapper of JSON-RPC).
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
pub const TOOL_NAMES: [&str; 5] = [
    "searchBlinko",
    "upsertBlinko",
    "updateBlinko",
    "deleteBlinko",
    "createComment",
];
pub const DEFERRED_TOOLS: [&str; 5] = [
    "webSearch",
    "webExtra",
    "createScheduledTask",
    "deleteScheduledTask",
    "listScheduledTasks",
];

#[derive(Debug, Serialize, Deserialize)]
pub struct McpStatusResponse {
    pub endpoint: String,
    pub legacy_endpoint: String,
    pub transport: String,
    pub protocol_versions: Vec<String>,
    pub tools: Vec<String>,
    pub deferred_tools: Vec<String>,
    pub legacy_sse_supported: bool,
    pub authentication: String,
    pub idle_timeout_seconds: u32,
}

pub fn tool_definitions() -> Vec<Value> {
    let boolean = json!({"type":"boolean", "default":false});
    let flag = json!({"type":["boolean","null"], "default":null});
    let content = json!({"type":"string", "minLength":1, "maxLength":32768});
    let id = json!({"type":"integer", "minimum":1, "maximum":2147483647});
    let kind = json!({"type":"string", "default":"blinko", "description":"note/1 => note, todo/2 => todo, other values => blinko"});
    vec![
        tool(
            "searchBlinko",
            "Search your own notes. AI query is unavailable in P8.1; days use UTC calendar dates.",
            json!({
                "searchText":{"type":"string","maxLength":4096,"default":""},
                "page":{"type":"integer","minimum":1,"maximum":1000000,"default":1},
                "size":{"type":"integer","minimum":1,"maximum":100,"default":30},
                "orderBy":{"type":"string","enum":["asc","desc"],"default":"desc"},
                "type":{"type":"integer","enum":[-1,0,1,2],"default":-1},
                "isArchived":{"type":["boolean","null"],"default":false},
                "isRecycle":boolean,"withoutTag":boolean,"withFile":boolean,"withLink":boolean,
                "hasTodo":boolean,"isUseAiQuery":boolean,
                "days":{"type":"integer","minimum":1,"maximum":36500}
            }),
            &[],
            true,
        ),
        tool(
            "upsertBlinko",
            "Create a note in your account (the frozen name does not imply update).",
            json!({"content":content,"type":kind}),
            &["content"],
            false,
        ),
        tool(
            "updateBlinko",
            "Update an owned note's content/type. Optional state flags are ignored, matching Blinko 1.8.8.",
            json!({
                "id":id,"content":content,"type":kind,"isArchived":flag,"isTop":flag,"isShare":flag,"isRecycle":flag
            }),
            &["id", "content"],
            false,
        ),
        tool(
            "deleteBlinko",
            "Atomically move 1..50 owned notes to the recycle bin; no physical deletion.",
            json!({
                "ids":{"type":"array","items":id,"minItems":1,"maxItems":50}
            }),
            &["ids"],
            false,
        ),
        tool(
            "createComment",
            "Create a comment on an owned note.",
            json!({"content":content,"noteId":id,"guestName":{"type":"string","maxLength":200}}),
            &["content", "noteId"],
            false,
        ),
    ]
}

fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    json!({"name":name,"description":description,
        "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        "annotations":{"readOnlyHint":read_only,"destructiveHint":false,"idempotentHint":read_only,"openWorldHint":false}})
}
