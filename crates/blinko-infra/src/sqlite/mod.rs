//! SQLite backend (A2).
//!
//! Only the pieces that are actually implemented live here. Each one must satisfy
//! the same port contract as its PostgreSQL counterpart; see
//! `docs/architecture/SQLITE_DIALECT.md` for the measured dialect differences that
//! make a straight copy of the PG SQL impossible.

pub mod backup;
pub mod blob;
pub mod configuration;
pub mod job_status;
pub mod mcp;
pub mod notes;
pub mod operations;
pub mod queue;
pub mod rag;
pub mod rag_config;
pub mod rag_enqueue;
pub mod rag_jobs;
pub mod rag_lifecycle;
pub mod relations;
pub mod scheduler;
pub mod schedules_management;
pub mod schema;
pub mod transfer;
pub mod webhook;

pub mod agent;
pub mod catalog;
pub mod conversations;
pub mod organization;

pub mod auth;
pub mod database;

pub mod attachment_jobs;
pub mod attachments;
pub mod comments;
pub mod references;
pub mod share;
pub mod tags;
