//! SQLite durable Agent execution journal.
mod journal;
mod repository;
pub use repository::SqliteAgentRepository;
pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS ai_agent_runs(run_id TEXT PRIMARY KEY REFERENCES ai_runs(id) ON DELETE CASCADE,tools TEXT NOT NULL CHECK(json_valid(tools)),phase TEXT NOT NULL DEFAULT 'preparing',model_rounds INTEGER NOT NULL DEFAULT 0 CHECK(model_rounds BETWEEN 0 AND 6),tool_calls INTEGER NOT NULL DEFAULT 0 CHECK(tool_calls BETWEEN 0 AND 8),capabilities_version INTEGER NOT NULL DEFAULT 1 CHECK(capabilities_version IN (1,2)),timezone TEXT,server_time INTEGER NOT NULL DEFAULT (CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)))",
    "CREATE TABLE IF NOT EXISTS ai_agent_rounds(run_id TEXT NOT NULL REFERENCES ai_agent_runs(run_id) ON DELETE CASCADE,round INTEGER NOT NULL CHECK(round BETWEEN 1 AND 6),response TEXT NOT NULL CHECK(json_valid(response)),results TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(results)),PRIMARY KEY(run_id,round))",
    "CREATE TABLE IF NOT EXISTS ai_agent_steps(id TEXT PRIMARY KEY,run_id TEXT NOT NULL REFERENCES ai_agent_runs(run_id) ON DELETE CASCADE,sequence INTEGER NOT NULL CHECK(sequence BETWEEN 1 AND 8),round INTEGER NOT NULL,call_id TEXT NOT NULL,alias TEXT NOT NULL,name TEXT NOT NULL,source TEXT NOT NULL CHECK(json_valid(source)),effect TEXT NOT NULL,arguments TEXT NOT NULL CHECK(json_valid(arguments)),target_snapshot TEXT CHECK(target_snapshot IS NULL OR json_valid(target_snapshot)),version INTEGER NOT NULL DEFAULT 1,state TEXT NOT NULL,result TEXT CHECK(result IS NULL OR json_valid(result)),error TEXT,approval_expires_at INTEGER NOT NULL,UNIQUE(run_id,sequence),UNIQUE(run_id,call_id),FOREIGN KEY(run_id,round) REFERENCES ai_agent_rounds(run_id,round))",
    "CREATE TABLE IF NOT EXISTS ai_agent_insight_sources(run_id TEXT NOT NULL REFERENCES ai_agent_runs(run_id) ON DELETE CASCADE,note_id INTEGER NOT NULL,revision INTEGER NOT NULL,PRIMARY KEY(run_id,note_id))",
    "CREATE TABLE IF NOT EXISTS ai_agent_answers(step_id TEXT PRIMARY KEY REFERENCES ai_agent_steps(id) ON DELETE CASCADE,request_id TEXT NOT NULL UNIQUE,expected_version INTEGER NOT NULL,responder_id INTEGER NOT NULL REFERENCES accounts(id),answer TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS ai_agent_tool_catalog(owner_id INTEGER NOT NULL REFERENCES accounts(id),server_id INTEGER NOT NULL REFERENCES remote_mcp_servers(id) ON DELETE CASCADE,name TEXT NOT NULL,fingerprint TEXT NOT NULL,revision INTEGER NOT NULL,definition TEXT NOT NULL CHECK(json_valid(definition)),PRIMARY KEY(owner_id,server_id,name))",
];

mod questions;
#[cfg(test)]
mod tests;

mod insights;
mod note_tools;
pub use note_tools::SqliteAgentNoteTools;
#[cfg(test)]
mod note_tools_tests;
