#![doc = "Public DTO, OpenAPI, event, and job contracts."]

pub mod ai;
pub mod api;
pub mod events;
pub mod jobs;
pub mod mcp;

pub const OPENAPI_JSON: &str = include_str!("openapi.json");

#[cfg(test)]
mod tests {
    use super::OPENAPI_JSON;

    #[test]
    fn openapi_document_is_valid_and_contains_p2_contracts() {
        let document: serde_json::Value =
            serde_json::from_str(OPENAPI_JSON).expect("OpenAPI JSON must be valid");

        assert_eq!(document["openapi"], "3.1.0");
        assert!(document["paths"]["/healthz"].is_object());
        assert!(document["paths"]["/readyz"].is_object());
        assert!(document["paths"]["/api/v2/setup/status"]["get"].is_object());
        assert!(document["paths"]["/api/v2/setup/initialize"]["post"].is_object());
        assert!(document["paths"]["/api/v2/auth/login"]["post"].is_object());
        assert!(document["paths"]["/api/v2/auth/profile"]["get"].is_object());
        assert!(document["paths"]["/api/v2/notes"]["get"].is_object());
        assert!(document["paths"]["/api/v2/notes"]["post"].is_object());
        assert!(document["paths"]["/api/v2/notes/{note_id}"]["patch"].is_object());
        assert!(document["paths"]["/api/v2/notes/{note_id}"]["delete"].is_object());
        assert!(document["paths"]["/api/v2/notes/{note_id}/trash"]["post"].is_object());
        assert!(document["paths"]["/api/v2/webhooks/status"]["get"].is_object());
        assert!(document["paths"]["/api/v2/webhooks/config"]["put"].is_object());
        assert_eq!(
            document["components"]["securitySchemes"]["bearerAuth"]["scheme"],
            "bearer"
        );
    }
}

pub mod rag;

pub mod mcp_client;

pub mod operations;

pub mod knowledge;

pub mod public_shares;

pub mod oauth;

pub mod conversations;

pub mod ai_catalog;

pub mod agent;

pub mod organization;

#[test]
fn v2_agent_schema_allows_the_complete_tool_catalog_and_waiting_question() {
    let document: serde_json::Value = serde_json::from_str(OPENAPI_JSON).unwrap();
    let schemas = &document["components"]["schemas"];
    assert!(
        schemas["AgentToolsResponse"]["properties"]["builtin"]["maxItems"]
            .as_u64()
            .unwrap()
            >= 7
    );
    assert!(
        schemas["AgentRunDetails"]["properties"]["phase"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "awaiting_answer")
    );
}
