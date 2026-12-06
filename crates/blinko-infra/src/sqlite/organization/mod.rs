//! SQLite organization storage. Model execution is kept outside transactions.
mod repository;
pub use crate::organization::{ApplyRequest, OrganizationView, Settings, Suggestion, Summary};
use blinko_core::{AppError, AppResult};
pub use repository::*;
fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite organization", e.to_string())
}
fn conflict() -> AppError {
    AppError::Conflict("Suggestion or note changed. Reload and generate again.".into())
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
fn hash(content: &str) -> String {
    use md5::{Digest, Md5};
    hex::encode(Md5::digest(content.as_bytes()))
}
pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS ai_organization_settings(owner_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,version INTEGER NOT NULL DEFAULT 1,automatic INTEGER NOT NULL DEFAULT 0,tags INTEGER NOT NULL DEFAULT 1,summary INTEGER NOT NULL DEFAULT 1,model_id TEXT,CHECK(tags OR summary))",
    "CREATE TABLE IF NOT EXISTS ai_organization(id TEXT PRIMARY KEY,owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,version INTEGER NOT NULL DEFAULT 1,origin TEXT NOT NULL CHECK(origin IN ('manual','automatic')),settings_version INTEGER NOT NULL,input_revision INTEGER NOT NULL,input_hash TEXT NOT NULL,options TEXT NOT NULL CHECK(json_valid(options)),requested_model TEXT,model TEXT,state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN ('queued','generating','ready','empty','failed','unknown','stale','applied','rejected','skipped')),result TEXT CHECK(result IS NULL OR (json_valid(result) AND length(CAST(result AS BLOB))<=16384)),error TEXT,receipt TEXT,job_id INTEGER REFERENCES jobs(id) ON DELETE SET NULL,dispatched_at INTEGER,created_at INTEGER NOT NULL)",
    "CREATE UNIQUE INDEX IF NOT EXISTS ai_organization_active_note ON ai_organization(note_id) WHERE state IN ('queued','generating')",
    "CREATE INDEX IF NOT EXISTS ai_organization_note_history ON ai_organization(owner_id,note_id,created_at DESC)",
    "CREATE TABLE IF NOT EXISTS ai_organization_summaries(note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,content TEXT NOT NULL CHECK(length(content)<=600),input_hash TEXT NOT NULL,suggestion_id TEXT REFERENCES ai_organization(id) ON DELETE SET NULL)",
    "CREATE TABLE IF NOT EXISTS ai_organization_dispatches(id TEXT PRIMARY KEY,owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,job_id INTEGER REFERENCES jobs(id) ON DELETE SET NULL,dispatched_at INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS ai_organization_dispatches_owner_time ON ai_organization_dispatches(owner_id,dispatched_at)",
];
#[cfg(test)]
mod tests;

mod worker;
pub use worker::{OrganizationJobHandler, register};
