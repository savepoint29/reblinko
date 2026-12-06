#![doc = "Infrastructure adapters for Blinko Rust."]
pub mod public_delivery;
pub mod resource_transfers;

pub mod ai;
pub mod attachment_jobs;
pub mod attachments;
pub mod auth;
pub mod backend;
pub mod barrier;
pub mod comments;
pub mod config;
pub mod jobs;
pub mod mcp;
pub mod media;
pub mod notes;
pub mod postgres;
pub mod queue;
pub mod references;
pub mod scheduler;
pub mod setup;
pub mod share;
pub mod sqlite;
pub mod storage;
pub mod tags;
pub mod webhook;
pub mod worker;

pub mod rag;

pub mod maintenance;

pub mod operations;

pub mod configuration;

pub mod accounts;

pub mod note_products;

pub mod product_reports;

pub mod schedules_management;

pub mod attachment_order;

pub mod oauth;

pub mod conversations;

pub mod agent;

pub mod organization;

pub mod platform_snapshot;

pub mod plugins;
pub mod two_factor;
