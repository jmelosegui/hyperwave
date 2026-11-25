//! hyperwave: a personal message bridge between messaging providers and MCP clients.
//!
//! The daemon receives the owner's messages from providers (Telegram in version 1), stores them in
//! SQLite and serves them to MCP clients over Streamable HTTP and to the CLI over a small REST API.
#![forbid(unsafe_code)]

pub mod agents;
pub mod cli;
pub mod client;
pub mod config;
pub mod daemon;
pub mod http;
pub mod hub;
pub mod logging;
pub mod mcp;
pub mod providers;
pub mod redact;
pub mod router;
pub mod service;
pub mod stdio;
pub mod store;
pub mod update;
pub mod version;
