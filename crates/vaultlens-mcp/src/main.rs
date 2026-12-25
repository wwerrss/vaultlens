use anyhow::Result;
use clap::Parser;
use tracing_subscriber::EnvFilter;
use vaultlens_mcp::cli::{Cli, run};

#[tokio::main]
async fn main() -> Result<()> {
    // Always log to stderr so stdout remains strictly reserved for MCP JSON-RPC frames.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let cli = Cli::parse();
    run(cli).await
}
