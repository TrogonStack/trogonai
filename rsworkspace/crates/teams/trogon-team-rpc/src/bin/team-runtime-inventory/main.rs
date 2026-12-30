//! Restricted checks and updates for independent Team runtime inventory owners.
//!
//! One operator NATS identity per invocation. Subcommands open only the
//! matching existing bucket: `directory` for `TEAM_DIRECTORY`, `acp` for
//! `TEAM_ACP_SESSIONS`. Checks only read the live record.
//! Never provisions streams or buckets, never reads ambient NATS
//! settings, and never takes authority from a worker CLI or Ready record.
//! Owner facts arrive as exact bounded JSON on stdin.

#[path = "../common/operator_nats.rs"]
mod operator_nats;

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Deserialize;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_std::env::SystemEnv;
use trogon_team_nats::{AcpSessionInventory, ProvisionedAcpSession, TeamDirectory};
use trogon_team_service::TeamServiceError;

use operator_nats::{exact_id, load_operator_nats};

mod constants;
use constants::{MAX_FACTS_BYTES, NATS_CONNECT_TIMEOUT};

/// Drive `TEAM_DIRECTORY` or `TEAM_ACP_SESSIONS` with a dedicated owner identity.
///
/// Use a read-only identity for checks and the corresponding directory
/// owner or ACP provisioner for updates. The broker enforces bucket access.
#[derive(Clone, Debug, Eq, PartialEq, Parser)]
#[command(name = "team-runtime-inventory")]
struct Options {
    /// Operator NATS identity file. Required; never inherited from ambient NATS settings.
    #[arg(long)]
    operator_nats_file: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
enum Command {
    /// Check, publish, or revoke collaboration → Team mappings in `TEAM_DIRECTORY`.
    Directory {
        #[command(subcommand)]
        action: DirectoryAction,
    },
    /// Check, publish, or revoke ACP Session owner records in `TEAM_ACP_SESSIONS`.
    Acp {
        #[command(subcommand)]
        action: AcpAction,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
enum DirectoryAction {
    /// Create or confirm the mapping. Identical facts recover the same revision.
    Register,
    /// Confirm the live mapping still matches these facts and revision.
    Check {
        /// Exact positive KV revision from a prior register receipt.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        expected_revision: u64,
    },
    /// Remove the mapping only when the facts and revision still match.
    Revoke {
        /// Exact positive KV revision from a prior register receipt.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        expected_revision: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
enum AcpAction {
    /// Create or confirm the Session owner. Identical facts recover the same revision.
    Provision,
    /// Confirm the live owner still matches these facts and revision.
    Check {
        /// Exact positive KV revision from a prior provision receipt.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        expected_revision: u64,
    },
    /// Remove the owner only when the facts and revision still match.
    Revoke {
        /// Exact positive KV revision from a prior provision receipt.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        expected_revision: u64,
    },
}

/// Trusted directory facts written by the authenticated directory owner.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryFacts {
    tenant_id: String,
    project_id: String,
    collaboration_ref: String,
    team_id: String,
}

#[derive(Debug, thiserror::Error)]
enum InventoryError {
    #[error("expected one matching owner record on stdin (at most {MAX_FACTS_BYTES} bytes)")]
    InvalidInput,
    #[error("inventory owner requires an explicit TLS operator identity file")]
    Identity,
    #[error("could not connect to the operator NATS endpoint")]
    Connection,
    #[error("could not open the protected runtime inventory bucket")]
    Open,
    #[error("runtime inventory access denied")]
    Denied,
    #[error("runtime inventory record not found")]
    NotFound,
    #[error("runtime inventory revision changed; re-read the live record and do not retry the previous command")]
    Conflict,
    #[error("runtime inventory outcome unconfirmed. Inspect the live record and do not retry the mutation")]
    Unavailable,
    #[error("inventory command succeeded but receipt output failed. Reconcile the original facts")]
    Receipt,
    #[error("could not verify the runtime inventory record")]
    CheckUnavailable,
    #[error("the live inventory facts or revision do not match")]
    Mismatch,
}

impl From<TeamServiceError> for InventoryError {
    fn from(error: TeamServiceError) -> Self {
        match error {
            TeamServiceError::InvalidInput => Self::InvalidInput,
            TeamServiceError::Denied => Self::Denied,
            TeamServiceError::NotFound => Self::NotFound,
            TeamServiceError::Conflict => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Options::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "team-runtime-inventory failed: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(options: Options) -> Result<(), InventoryError> {
    let config = load_operator_nats(&options.operator_nats_file, &SystemEnv).map_err(|_| InventoryError::Identity)?;
    let facts = read_facts(io::stdin().lock())?;
    let js = connect(&config, &options.command).await?;
    let (status, revision) = dispatch(&js, options.command, &facts).await?;
    write_receipt(io::stdout().lock(), status, revision)
}

fn check_receipt<T: Eq>(
    resolved: Result<(T, u64), TeamServiceError>,
    expected: &T,
    expected_revision: u64,
) -> Result<(&'static str, u64), InventoryError> {
    match resolved {
        Ok((live, revision)) if &live == expected && revision == expected_revision => Ok(("matched", revision)),
        Ok(_) => Err(InventoryError::Mismatch),
        Err(TeamServiceError::Denied) => Err(InventoryError::Denied),
        Err(TeamServiceError::NotFound) => Err(InventoryError::NotFound),
        Err(TeamServiceError::InvalidInput) => Err(InventoryError::InvalidInput),
        Err(_) => Err(InventoryError::CheckUnavailable),
    }
}

async fn connect(config: &NatsConfig, command: &Command) -> Result<async_nats::jetstream::Context, InventoryError> {
    let prefix = DottedNatsToken::new(match command {
        Command::Directory { .. } => "_INBOX.teams.directory",
        Command::Acp { .. } => "_INBOX.teams.acp",
    })
    .map_err(|_| InventoryError::Identity)?;
    let client = connect_once_with_inbox_prefix(config, config.auth.clone(), NATS_CONNECT_TIMEOUT, &prefix)
        .await
        .map_err(|_| InventoryError::Connection)?;
    Ok(async_nats::jetstream::new(client))
}

async fn dispatch(
    js: &async_nats::jetstream::Context,
    command: Command,
    input: &[u8],
) -> Result<(&'static str, u64), InventoryError> {
    match command {
        Command::Directory { action } => {
            let facts = parse_directory_facts(input)?;
            let directory = TeamDirectory::open(js).await.map_err(|_| InventoryError::Open)?;
            match action {
                DirectoryAction::Register => {
                    let revision = directory
                        .register(
                            &facts.tenant_id,
                            &facts.project_id,
                            &facts.collaboration_ref,
                            &facts.team_id,
                        )
                        .await?;
                    Ok(("registered", revision))
                }
                DirectoryAction::Check { expected_revision } => check_receipt(
                    directory
                        .resolve(&facts.tenant_id, &facts.project_id, &facts.collaboration_ref)
                        .await,
                    &facts.team_id,
                    expected_revision,
                ),
                DirectoryAction::Revoke { expected_revision } => {
                    directory
                        .revoke(
                            &facts.tenant_id,
                            &facts.project_id,
                            &facts.collaboration_ref,
                            &facts.team_id,
                            expected_revision,
                        )
                        .await?;
                    Ok(("revoked", expected_revision))
                }
            }
        }
        Command::Acp { action } => {
            let session = parse_acp_facts(input)?;
            let inventory = AcpSessionInventory::open(js).await.map_err(|_| InventoryError::Open)?;
            match action {
                AcpAction::Provision => {
                    let revision = inventory.provision(&session).await?;
                    Ok(("provisioned", revision))
                }
                AcpAction::Check { expected_revision } => check_receipt(
                    inventory.resolve(&session.tenant_id, &session.caller_id).await,
                    &session,
                    expected_revision,
                ),
                AcpAction::Revoke { expected_revision } => {
                    inventory.revoke(&session, expected_revision).await?;
                    Ok(("revoked", expected_revision))
                }
            }
        }
    }
}

fn write_receipt(mut output: impl Write, status: &str, revision: u64) -> Result<(), InventoryError> {
    writeln!(output, "{{\"status\":\"{status}\",\"revision\":{revision}}}")
        .and_then(|()| output.flush())
        .map_err(|_| InventoryError::Receipt)
}

fn read_facts(input: impl Read) -> Result<Vec<u8>, InventoryError> {
    let mut bytes = Vec::new();
    let size = input
        .take(MAX_FACTS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| InventoryError::InvalidInput)?;
    if size as u64 > MAX_FACTS_BYTES || bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(InventoryError::InvalidInput);
    }
    Ok(bytes)
}

fn parse_directory_facts(bytes: &[u8]) -> Result<DirectoryFacts, InventoryError> {
    let facts: DirectoryFacts = serde_json::from_slice(bytes).map_err(|_| InventoryError::InvalidInput)?;
    validate_directory(&facts)?;
    Ok(facts)
}

fn parse_acp_facts(bytes: &[u8]) -> Result<ProvisionedAcpSession, InventoryError> {
    let session: ProvisionedAcpSession = serde_json::from_slice(bytes).map_err(|_| InventoryError::InvalidInput)?;
    validate_acp(&session)?;
    Ok(session)
}

fn validate_directory(facts: &DirectoryFacts) -> Result<(), InventoryError> {
    if !exact_id(&facts.tenant_id)
        || !exact_id(&facts.project_id)
        || !exact_id(&facts.collaboration_ref)
        || !exact_id(&facts.team_id)
    {
        return Err(InventoryError::InvalidInput);
    }
    Ok(())
}

fn validate_acp(session: &ProvisionedAcpSession) -> Result<(), InventoryError> {
    if !exact_id(&session.broker_account)
        || session.agent_revision == 0
        || !exact_id(&session.tenant_id)
        || !exact_id(&session.project_id)
        || !exact_id(&session.agent_id)
        || !exact_id(&session.namespace)
        || !exact_id(&session.session_id)
        || !exact_id(&session.installation_id)
        || !exact_id(&session.native_session_id)
        || !exact_id(&session.caller_id)
        || !exact_id(&session.collaboration_ref)
        || session.expires_at_ms == 0
    {
        return Err(InventoryError::InvalidInput);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
