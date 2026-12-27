//! `trogon-agent-vault-trusted-fill-worker` binary: answers the Agent Vault
//! service's trusted-fill requests by driving the agent's browser page.
//!
//! The password store is OpenBao (`OPENBAO_ADDR`, `OPENBAO_TOKEN`,
//! `OPENBAO_ALLOW_PLAINTEXT`, read by name and never printed), the same one
//! the service writes to.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::Parser;
use trogon_agent_vault_service::constants::{OPENBAO_ADDR, OPENBAO_ALLOW_PLAINTEXT, OPENBAO_TOKEN};
use trogon_agent_vault_trusted_fill_worker::TRUSTED_FILL_SUBJECT;
use trogon_agent_vault_trusted_fill_worker::directory::TemplateDirectory;
use trogon_agent_vault_trusted_fill_worker::driver::{FillConfig, SuccessCondition};
use trogon_agent_vault_trusted_fill_worker::kv_ledger::{DEFAULT_IN_PROGRESS_GRACE, DEFAULT_LEDGER_TTL, KvLedger};
use trogon_agent_vault_trusted_fill_worker::passwords::CredentialPasswords;
use trogon_agent_vault_trusted_fill_worker::serve::Server;
use trogon_agent_vault_trusted_fill_worker::worker::TrustedFillWorker;
use trogon_std::env::SystemEnv;

#[derive(Debug, Parser)]
#[command(
    name = "trogon-agent-vault-trusted-fill-worker",
    about = "Agent Vault trusted-fill worker (ADR#0119)"
)]
struct Cli {
    #[arg(long, env = "AGENT_VAULT_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS credentials file.
    #[arg(long, env = "AGENT_VAULT_NATS_CREDS")]
    nats_creds: Option<std::path::PathBuf>,
    /// NATS subject to answer on.
    #[arg(long, env = "AGENT_VAULT_TRUSTED_FILL_SUBJECT", default_value = TRUSTED_FILL_SUBJECT)]
    subject: String,
    /// DevTools WebSocket URL of a session's page, with one `{session}`
    /// placeholder for the session id (the page's DevTools target id).
    #[arg(
        long,
        env = "AGENT_VAULT_BROWSER_ENDPOINT",
        default_value = "ws://127.0.0.1:9222/devtools/page/{session}"
    )]
    browser_endpoint: String,
    /// Count a page whose path starts with this prefix as signed in, instead
    /// of the login form going away.
    #[arg(long, env = "AGENT_VAULT_SUCCESS_PATH_PREFIX")]
    success_path_prefix: Option<String>,
    /// Seconds to wait for the site's answer after submitting.
    #[arg(long, env = "AGENT_VAULT_SETTLE_SECONDS", default_value_t = 10)]
    settle_seconds: u64,
    /// Seconds a recorded outcome answers a repeat of its idempotency key.
    #[arg(long, env = "AGENT_VAULT_TRUSTED_FILL_LEDGER_TTL_SECONDS", default_value_t = DEFAULT_LEDGER_TTL.as_secs())]
    ledger_ttl_seconds: u64,
    /// Seconds after which another worker's unfinished claim on a key is
    /// treated as a worker that died mid-fill.
    #[arg(long, env = "AGENT_VAULT_TRUSTED_FILL_IN_PROGRESS_SECONDS", default_value_t = DEFAULT_IN_PROGRESS_GRACE.as_secs())]
    in_progress_seconds: u64,
}

fn openbao_from_env(env: &impl trogon_std::env::ReadEnv) -> Result<trogon_secret_store::OpenBaoSecretStore> {
    let address = env
        .var(OPENBAO_ADDR)
        .with_context(|| format!("{OPENBAO_ADDR} must be set"))?;
    let token = env
        .var(OPENBAO_TOKEN)
        .with_context(|| format!("{OPENBAO_TOKEN} must be set"))?;
    let allow_plaintext = env.var(OPENBAO_ALLOW_PLAINTEXT);
    let transport = match allow_plaintext.as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("false") => trogon_secret_store::OpenBaoTransport::TlsRequired,
        Ok("true") => trogon_secret_store::OpenBaoTransport::PlaintextAllowed,
        Ok(other) => anyhow::bail!("{OPENBAO_ALLOW_PLAINTEXT} must be true or false, got '{other}'"),
        Err(error) => anyhow::bail!("failed to read {OPENBAO_ALLOW_PLAINTEXT}: {error}"),
    };
    trogon_secret_store::OpenBaoSecretStore::new(address, token, transport)
        .context("OpenBao secret store configuration")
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
                "the trusted-fill worker stopped on an error"
            );
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let directory = TemplateDirectory::new(cli.browser_endpoint)?;
    let mut config = FillConfig {
        settle_timeout: Duration::from_secs(cli.settle_seconds),
        ..FillConfig::default()
    };
    if let Some(prefix) = cli.success_path_prefix {
        config.success = SuccessCondition::PathPrefix(prefix);
    }
    let passwords = CredentialPasswords::new(openbao_from_env(&SystemEnv)?);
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
    let ledger = KvLedger::open(
        &async_nats::jetstream::new(nats.clone()),
        Duration::from_secs(cli.ledger_ttl_seconds),
    )
    .await
    .context("failed to open the trusted-fill ledger bucket")?
    .with_in_progress_grace(Duration::from_secs(cli.in_progress_seconds));
    let worker = Arc::new(TrustedFillWorker::new(
        Arc::new(directory),
        Arc::new(passwords),
        config,
        Arc::new(ledger),
    ));
    let server = Server::bind(nats, &cli.subject, worker).await?;
    tracing::info!(subject = %cli.subject, "trusted-fill worker ready");
    server
        .run(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    Ok(())
}
