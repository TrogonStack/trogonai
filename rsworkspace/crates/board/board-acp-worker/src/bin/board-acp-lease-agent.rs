//! The lease program of a sandboxed Board task: serves the agent's ACP stdio
//! on a loopback port inside the sandbox. A lease program takes no arguments,
//! so its settings come from the environment (see
//! [`board_acp_worker::lease_agent::settings_from_env`]).

use anyhow::Result;
use board_acp_worker::lease_agent;
use tracing_subscriber::EnvFilter;
use trogon_std::env::SystemEnv;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .init();
    let (port, command) = lease_agent::settings_from_env(&SystemEnv)?;
    lease_agent::serve_on(port, command).await
}
