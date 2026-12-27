//! `trogon-agent-vault-service` binary: provisions the Agent Vault topology,
//! serves its commands and queries, and runs its processors.
//!
//! By default the secret store is OpenBao (`OPENBAO_ADDR`, `OPENBAO_TOKEN`,
//! `OPENBAO_ALLOW_PLAINTEXT`, read by name and never printed), profiles live in
//! a NATS key-value bucket, and project administrators are read live from the
//! project membership bucket the policy plane maintains (it must exist).
//! `--static-project-admins` with `--project-admin` is the explicit local-dev
//! fallback that names administrators at start up instead.
//! `--in-memory-ports` swaps all three for process memory.
//!
//! Processors run on real adapters by default: a Stripe-compatible HTTP API
//! for cards and payments (`AGENT_VAULT_STRIPE_BASE_URL`, and the API key in
//! the environment variable named by `AGENT_VAULT_STRIPE_API_KEY_ENV`), and
//! NATS request-reply workers for trusted fill and sandbox binding.
//! `--fake-processors` keeps the fakes for local runs, in a build with the
//! `fake-processors` feature. `serve` and `processors` share nothing but NATS,
//! so the processors may run in another process or on several instances;
//! `serve --no-processors` answers requests only.

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::{Args, Parser, Subcommand};
use trogon_agent_vault_service::adapters::sandbox_binding::{NatsSandboxBinding, SANDBOX_BIND_SUBJECT};
use trogon_agent_vault_service::adapters::stripe::{StripeConfig, StripeProcessor};
use trogon_agent_vault_service::adapters::trusted_fill::{NatsTrustedFill, TRUSTED_FILL_SUBJECT};
use trogon_agent_vault_service::config_admins::ConfigProjectAdministration;
use trogon_agent_vault_service::host;
use trogon_agent_vault_service::kv_profiles::KvProfileStore;
use trogon_agent_vault_service::kv_project_administration::KvProjectAdministration;
use trogon_agent_vault_service::memory::InMemoryPorts;
use trogon_agent_vault_service::ports::ProjectAdministration;
use trogon_agent_vault_service::processors::Processors;
use trogon_agent_vault_service::secret_store::CredentialSecretStore;
use trogon_agent_vault_service::service::{AgentVaultService, Ports};
use trogon_agent_vault_service::store::VaultStore;
use trogon_agent_vault_service::subjects::AgentVaultSubjects;
use trogon_agent_vault_service::{serve, topology};
use trogon_decider_nats::JetStreamStore;
use trogon_std::env::SystemEnv;

#[derive(Debug, Parser)]
#[command(name = "trogon-agent-vault-service", about = "Agent Vault service (ADR#0119)")]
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
    /// Create the event stream and the snapshot and profile buckets.
    Provision,
    /// Answer Agent Vault commands and queries.
    Serve(ServeArgs),
    /// Run only the processors, without answering requests.
    Processors(ServeArgs),
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Hold secrets, profiles and project administrators in this process's
    /// memory instead of OpenBao, the profile bucket and the project membership
    /// bucket. They are lost on exit.
    #[arg(long, env = "AGENT_VAULT_IN_MEMORY_PORTS")]
    in_memory_ports: bool,
    /// Run the processors on fake adapters instead of the real ones. Only a
    /// build with the `fake-processors` feature can.
    #[arg(long, env = "AGENT_VAULT_FAKE_PROCESSORS")]
    fake_processors: bool,
    /// Answer requests without running the processors in this process; run
    /// them with the `processors` subcommand.
    #[arg(long, env = "AGENT_VAULT_NO_PROCESSORS", conflicts_with = "fake_processors")]
    no_processors: bool,
    /// Base URL of the Stripe-compatible card and payment API.
    #[arg(long, env = "AGENT_VAULT_STRIPE_BASE_URL", default_value = "https://api.stripe.com/")]
    stripe_base_url: String,
    /// Name of the environment variable that holds the card and payment API
    /// key. The key itself is read from that variable and never printed.
    #[arg(long, env = "AGENT_VAULT_STRIPE_API_KEY_ENV", default_value = "STRIPE_API_KEY")]
    stripe_api_key_env: String,
    /// NATS subject of the trusted-fill worker.
    #[arg(long, env = "AGENT_VAULT_TRUSTED_FILL_SUBJECT", default_value = TRUSTED_FILL_SUBJECT)]
    trusted_fill_subject: String,
    /// NATS subject of the sandbox binding worker.
    #[arg(long, env = "AGENT_VAULT_SANDBOX_BIND_SUBJECT", default_value = SANDBOX_BIND_SUBJECT)]
    sandbox_bind_subject: String,
    /// Local development only: take project administrators from
    /// `--project-admin` instead of the live project membership bucket. A
    /// removed administrator stays one until the process restarts.
    #[arg(long, env = "AGENT_VAULT_STATIC_PROJECT_ADMINS")]
    static_project_admins: bool,
    /// `project=principal`: a principal that administers a project. Repeatable.
    /// Read only with `--static-project-admins`.
    #[arg(long = "project-admin", env = "AGENT_VAULT_PROJECT_ADMINS", value_delimiter = ',')]
    project_admins: Vec<String>,
}

fn openbao_from_env(env: &impl trogon_std::env::ReadEnv) -> Result<trogon_secret_store::OpenBaoSecretStore> {
    let address = env
        .var(trogon_agent_vault_service::constants::OPENBAO_ADDR)
        .with_context(|| format!("{} must be set", trogon_agent_vault_service::constants::OPENBAO_ADDR))?;
    let token = env
        .var(trogon_agent_vault_service::constants::OPENBAO_TOKEN)
        .with_context(|| format!("{} must be set", trogon_agent_vault_service::constants::OPENBAO_TOKEN))?;
    let allow_plaintext = env.var(trogon_agent_vault_service::constants::OPENBAO_ALLOW_PLAINTEXT);
    let transport = match allow_plaintext.as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("false") => trogon_secret_store::OpenBaoTransport::TlsRequired,
        Ok("true") => trogon_secret_store::OpenBaoTransport::PlaintextAllowed,
        Ok(other) => anyhow::bail!(
            "{} must be true or false, got '{other}'",
            trogon_agent_vault_service::constants::OPENBAO_ALLOW_PLAINTEXT
        ),
        Err(error) => anyhow::bail!(
            "failed to read {}: {error}",
            trogon_agent_vault_service::constants::OPENBAO_ALLOW_PLAINTEXT
        ),
    };
    trogon_secret_store::OpenBaoSecretStore::new(address, token, transport)
        .context("OpenBao secret store configuration")
}

async fn project_administration(
    args: &ServeArgs,
    js: &async_nats::jetstream::Context,
) -> Result<std::sync::Arc<dyn ProjectAdministration>> {
    if args.static_project_admins {
        tracing::warn!("project administrators come from --project-admin and do not follow membership changes");
        return Ok(std::sync::Arc::new(ConfigProjectAdministration::from_entries(
            &args.project_admins,
        )?));
    }
    anyhow::ensure!(
        args.project_admins.is_empty(),
        "--project-admin needs --static-project-admins; by default administrators are read from the project membership bucket"
    );
    let admins = KvProjectAdministration::open(js)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("project membership source")?;
    Ok(std::sync::Arc::new(admins))
}

async fn build_ports(
    args: &ServeArgs,
    js: &async_nats::jetstream::Context,
    topology: &topology::AgentVaultTopology,
) -> Result<Ports> {
    if args.in_memory_ports {
        return Ok(InMemoryPorts::new().ports());
    }
    let admins = project_administration(args, js).await?;
    Ok(Ports {
        secrets: std::sync::Arc::new(CredentialSecretStore::new(openbao_from_env(&SystemEnv)?)),
        profiles: std::sync::Arc::new(KvProfileStore::new(topology.profiles.clone())),
        admins,
    })
}

/// A service whose view of the world is the events stream alone, so it can
/// restart, or run beside another instance, and see the same items.
fn build_service(
    js: &async_nats::jetstream::Context,
    topology: &topology::AgentVaultTopology,
    ports: Ports,
) -> Result<AgentVaultService<impl VaultStore>> {
    let store = JetStreamStore::builder(js.clone(), topology.events.clone(), topology.snapshots.clone())
        .with_subject_resolver(AgentVaultSubjects::new()?);
    Ok(AgentVaultService::following_with_snapshots(
        store,
        ports,
        topology.events.clone(),
        topology.projection.clone(),
        trogon_agent_vault_service::constants::PROJECTION_SAVE_EVERY,
    ))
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
            let topology = topology::open(&js).await?;
            let service = build_service(&js, &topology, build_ports(&args, &js, &topology).await?)?;
            let endpoints = host::endpoints(&service)?;
            let server = serve::AgentVaultServer::bind(nats.clone(), endpoints).await?;
            let stop = tokio_util::sync::CancellationToken::new();
            let processors = start_processors(&service, &args, &nats, &stop)?;
            server.run(shutdown).await;
            stop.cancel();
            if let Some(handle) = processors {
                handle.await?;
            }
        }
        Command::Processors(args) => {
            let topology = topology::open(&js).await?;
            let service = build_service(&js, &topology, build_ports(&args, &js, &topology).await?)?;
            let stop = tokio_util::sync::CancellationToken::new();
            let Some(handle) = start_processors(&service, &args, &nats, &stop)? else {
                anyhow::bail!("the processors subcommand cannot run with --no-processors");
            };
            shutdown.await;
            stop.cancel();
            handle.await?;
        }
    }
    Ok(())
}

#[cfg(feature = "fake-processors")]
fn fake_processors() -> Result<Processors> {
    Ok(trogon_agent_vault_service::fake_processors::FakeProcessors::new().processors())
}

#[cfg(not(feature = "fake-processors"))]
fn fake_processors() -> Result<Processors> {
    anyhow::bail!("--fake-processors needs a build with the `fake-processors` feature")
}

fn real_processors(args: &ServeArgs, nats: &async_nats::Client) -> Result<Processors> {
    let config = StripeConfig::from_env(&args.stripe_base_url, &args.stripe_api_key_env)
        .context("card and payment processor configuration")?;
    let stripe = std::sync::Arc::new(StripeProcessor::new(config).map_err(|error| anyhow::anyhow!("{error}"))?);
    Ok(Processors {
        card_capture: stripe.clone(),
        payments: stripe,
        trusted_fill: std::sync::Arc::new(NatsTrustedFill::new(nats.clone()).with_subject(&args.trusted_fill_subject)),
        sandbox: std::sync::Arc::new(NatsSandboxBinding::new(nats.clone()).with_subject(&args.sandbox_bind_subject)),
    })
}

fn start_processors<S: trogon_agent_vault_service::store::VaultStore>(
    service: &AgentVaultService<S>,
    args: &ServeArgs,
    nats: &async_nats::Client,
    stop: &tokio_util::sync::CancellationToken,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    if args.no_processors {
        tracing::warn!("processors are not running here; started use attempts and reserved cards will not progress");
        return Ok(None);
    }
    let processors = if args.fake_processors {
        fake_processors()?
    } else {
        real_processors(args, nats)?
    };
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
