use std::path::PathBuf;

use slides_mcp_server::config::{ServerConfig, ALLOWED_DIRS_ENV};

const USAGE: &str = "\
slides-mcp-server — an MCP server for PowerPoint decks, over stdio

Usage: slides-mcp-server [--allow-dir <DIR>]...

Options:
  --allow-dir <DIR>  A directory the tools may read and write; repeatable.
                     Adds to SLIDES_MCP_ALLOWED_DIRS. With neither, the working
                     directory is allowed, unless it is the file-system root.
  -h, --help         Print this help.
  -V, --version      Print the version.

Logs go to stderr; set RUST_LOG (e.g. RUST_LOG=debug) to change the level.";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use rmcp::{transport::stdio, ServiceExt};

    let mut allow_dirs = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--allow-dir" => match args.next() {
                Some(dir) => allow_dirs.push(PathBuf::from(dir)),
                None => anyhow::bail!("--allow-dir needs a directory\n\n{USAGE}"),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("slides-mcp-server {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => anyhow::bail!("unknown argument '{other}'\n\n{USAGE}"),
        }
    }

    // stdout carries the protocol, so logs go to stderr.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let config = ServerConfig::from_env_and_args(&allow_dirs);
    if config.allowed_dirs().is_empty() {
        tracing::warn!(
            "no directory is allowed; file tools will fail until {ALLOWED_DIRS_ENV} or --allow-dir names one"
        );
    } else {
        tracing::info!(allowed = ?config.allowed_dirs(), "serving");
    }
    let running = match slides_mcp_server::SlidesServer::with_config(config)
        .serve(stdio())
        .await
    {
        Ok(running) => running,
        // A stateless (2026-07-28) client never sends `initialize`; its closing stdin
        // is the end of the session, not a failure.
        Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    running.waiting().await?;
    Ok(())
}
