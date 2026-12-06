use crate::domain::agent::{AgentToolDefinition, ToolEffect, ToolSource};
use serde_json::json;

#[must_use]
pub fn builtin_tool_definitions() -> Vec<AgentToolDefinition> {
    let positive = json!({"type":"integer","minimum":1});
    let body = json!({"type":"string","description":"New note body, at most 12288 UTF-8 bytes"});
    let mut tools: Vec<_> = [
        ("search", "Search your active notes", json!({"query":{"type":"string","minLength":1},"limit":{"type":"integer","minimum":1,"maximum":10}}), vec!["query"], ToolEffect::Read),
        ("get", "Read a page of your active note", json!({"note_id":positive,"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":4000}}), vec!["note_id"], ToolEffect::Read),
        ("create", "Propose creating a private note; confirmation required", json!({"content":body}), vec!["content"], ToolEffect::ConfirmLocalWrite),
        ("update_content", "Propose replacing your note body; confirmation required", json!({"note_id":positive,"content":body}), vec!["note_id","content"], ToolEffect::ConfirmLocalWrite),
    ].into_iter().map(|(name, description, properties, required, effect)| AgentToolDefinition {
        alias: format!("notes_{name}"), name: format!("notes.{name}"), description: description.into(),
        input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}), effect, source: ToolSource::Builtin,
    }).collect();
    let range = json!({
        "date_from":{"type":"string","description":"Inclusive local YYYY-MM-DD"},
        "date_to":{"type":"string","description":"Inclusive local YYYY-MM-DD"},
        "timezone":{"type":"string","description":"Use the trusted timezone in this run"},
        "include_archived":{"type":"boolean","default":false},
        "types":{"type":"array","items":{"type":"integer","enum":[0,1,2]},"maxItems":3,"uniqueItems":true},
        "tag_ids":{"type":"array","items":{"type":"integer","minimum":1},"maxItems":10,"uniqueItems":true}
    });
    for (alias, name, description, properties, required, effect) in [
        (
            "notes_summarize_range",
            "notes.summarize_range",
            "Read ALL own notes in a date range for a complete review, not a top-k sample. Too-large ranges end this run. Never invent coverage.",
            range.clone(),
            vec!["date_from", "date_to", "timezone"],
            ToolEffect::Read,
        ),
        (
            "notes_stats",
            "notes.stats",
            "Database exact counts, active days, months, tags and attachment reference counts in an inclusive date range. Use for numeric questions, never estimate from search.",
            range,
            vec!["date_from", "date_to", "timezone"],
            ToolEffect::Read,
        ),
        (
            "interaction_ask_user",
            "interaction.ask_user",
            "Ask ONE necessary clarification and wait for the user. Must be the only call in this round. This is not authorization to write.",
            json!({"question":{"type":"string","minLength":1,"maxLength":500},"options":{"type":"array","items":{"type":"string","minLength":1,"maxLength":100},"minItems":2,"maxItems":5,"uniqueItems":true}}),
            vec!["question"],
            ToolEffect::AskUser,
        ),
    ] {
        tools.push(AgentToolDefinition { alias:alias.into(), name:name.into(),description:description.into(), input_schema:json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),effect,source:ToolSource::Builtin });
    }
    tools
}

/// Shared local argument validation for model rounds and executor boundaries.
pub fn validate_builtin_arguments(name: &str, args: &serde_json::Value) -> crate::AppResult<()> {
    super::machine::validate_builtin(name, args)
}
