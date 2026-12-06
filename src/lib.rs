//! slides-mcp-server — MCP server for creating, editing, and exporting
//! PowerPoint (.pptx) presentations, powered by `zavora-slide`.
//!
//! [`SlidesServer::new`] scopes file access to the directories in
//! `SLIDES_MCP_ALLOWED_DIRS`, or else the working directory;
//! [`SlidesServer::with_config`] takes an explicit [`config::ServerConfig`].

pub mod config;
pub mod error;
pub mod paths;
pub mod server;
pub mod store;
pub mod templates;
pub mod types;

pub use server::SlidesServer;
