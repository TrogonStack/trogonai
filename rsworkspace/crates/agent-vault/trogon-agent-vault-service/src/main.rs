//! `trogon-agent-vault-service` binary: provisions the Agent Vault topology
//! and serves its commands and queries.
//!
//! No production secret store, profile store, project directory or processor
//! exists yet. `serve` therefore refuses to start unless told to run on the
//! in-memory ports, and runs the processors only in a build with the
//! `fake-processors` feature.

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::{Args, Parser, Subcommand};
use trogon_agent_vault_service::host;
use trogon_agent_vault_service::memory::InMemoryPorts;
use trogon_agent_vault_service::service::AgentVaultService;
use trogon_agent_vault_service::subjects::AgentVaultSubjects;
use trogon_agent_vault_service::{serve, topology};
use trogon_decider_nats::JetStreamStore;

#[derive(Debug, Parser)]
#[command(name = "trogon-agent-vault-service", about = "Agent Vault service (ADR#0116)")]
struct Cli {
    #[arg(long, env = "AGENT_VAULT_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS credentials file.
    #[arg(long, env = "AGENT_VAULT_NATS_CREDS")]
    nats_creds: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create the event stream and the snapshot bucket.
    Provision,
    /// Answer Agent Vault commands and queries.
    Serve(ServeArgs),
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Hold secrets, profiles and project administrators in this process's
    /// memory. They are lost on exit; no production adapter exists yet.
    #[arg(long, env = "AGENT_VAULT_IN_MEMORY_PORTS")]
    in_memory_ports: bool,
    /// Run the processors on fake adapters. Only a build with the
    /// `fake-processors` feature can.
    #[arg(long, env = "AGENT_VAULT_FAKE_PROCESSORS")]
    fake_processors: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(
                error = format!("{error:#}"),
                "trogon-agent-vault-service stopped on an error"
            );
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let options = match &cli.nats_creds {
        Some(path) => async_nats::ConnectOptions::with_credentials_file(path.clone())
            .await
            .context("failed to read the NATS credentials file")?,
        None => async_nats::ConnectOptions::new(),
    };
    let nats = options
        .connect(&cli.nats_url)
        .await
        .context("failed to connect to NATS")?;
    let js = async_nats::jetstream::new(nats.clone());
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    match cli.command {
        Command::Provision => {
            topology::open(&js).await?;
            tracing::info!("agent vault topology provisioned");
        }
        Command::Serve(args) => {
            if !args.in_memory_ports {
                anyhow::bail!(
                    "no production secret store, profile store or project directory exists yet; \
                     pass --in-memory-ports to run on process memory"
                );
            }
            let topology = topology::open(&js).await?;
            let store = JetStreamStore::builder(js.clone(), topology.events, topology.snapshots)
                .with_subject_resolver(AgentVaultSubjects::new()?);
            let service = AgentVaultService::new(store, InMemoryPorts::new().ports());
            let endpoints = host::endpoints(&service)?;
            let server = serve::AgentVaultServer::bind(nats, endpoints).await?;
            let stop = tokio_util::sync::CancellationToken::new();
            let processors = start_processors(&service, &args, &stop)?;
            server.run(shutdown).await;
            stop.cancel();
            if let Some(handle) = processors {
                handle.await?;
            }
        }
    }
    Ok(())
}

#[cfg(feature = "fake-processors")]
fn start_processors<S: trogon_agent_vault_service::store::VaultStore>(
    service: &AgentVaultService<S>,
    args: &ServeArgs,
    stop: &tokio_util::sync::CancellationToken,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    if !args.fake_processors {
        tracing::warn!("processors are not running; started use attempts and reserved cards will not progress");
        return Ok(None);
    }
    let processors = trogon_agent_vault_service::fake_processors::FakeProcessors::new().processors();
    let service = service.clone();
    let stop = stop.clone();
    Ok(Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(trogon_agent_vault_service::constants::PROCESSOR_TICK);
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                _ = tick.tick() => {
                    let report = service.run_processors_once(&processors).await;
                    if report != Default::default() {
                        tracing::debug!(?report, "processor pass finished");
                    }
                }
            }
        }
    })))
}

#[cfg(not(feature = "fake-processors"))]
fn start_processors<S: trogon_agent_vault_service::store::VaultStore>(
    _service: &AgentVaultService<S>,
    args: &ServeArgs,
    _stop: &tokio_util::sync::CancellationToken,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    if args.fake_processors {
        anyhow::bail!("no production processor exists yet; only a build with the `fake-processors` feature runs them");
    }
    tracing::warn!("processors are not running; started use attempts and reserved cards will not progress");
    Ok(None)
}
