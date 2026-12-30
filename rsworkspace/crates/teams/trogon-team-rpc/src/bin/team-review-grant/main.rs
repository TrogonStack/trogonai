//! Dedicated trusted policy operator for Session `review_focus` input grants.
//!
//! One operator NATS identity and one tenant per invocation. Subcommands drive
//! [`SessionInputGrantPublisher`] against the already-provisioned
//! `TEAM_INPUT_GRANTS` bucket. Grant facts and receipts arrive as exact bounded
//! JSON on stdin. Never provisions the bucket, never reads ambient NATS
//! settings, and never prints receipts or secrets on failure.

mod constants;

#[path = "../common/operator_nats.rs"]
mod operator_nats;

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Deserialize;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_std::env::SystemEnv;
use trogon_team_nats::{SessionInputGrantPublisher, SessionInputGrantReceipt, TrustedSessionInputGrant};
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::TenantId;

use constants::{MAX_FACTS_BYTES, NATS_CONNECT_TIMEOUT};
use operator_nats::{exact_id, load_operator_nats};

/// Drive `TEAM_INPUT_GRANTS` with a dedicated trusted publisher identity.
///
/// Use a read-capable identity for checks and the matching grant publisher for
/// mutations. The broker enforces bucket access. Store returned receipts only
/// in the trusted caller's database.
#[derive(Clone, Debug, Eq, PartialEq, Parser)]
#[command(name = "team-review-grant")]
struct Options {
    /// Operator NATS identity file. Required; never inherited from ambient NATS settings.
    #[arg(long)]
    operator_nats_file: PathBuf,
    /// Tenant whose Session input grants this owner commands.
    #[arg(long)]
    tenant: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
enum Command {
    /// Create a grant only when the key is absent.
    Issue,
    /// Return the exact current receipt for reconciliation, including after expiry.
    Check,
    /// Renew a live grant only when the exact receipt still matches.
    Replace,
    /// Remove a grant only when the exact receipt still matches.
    Revoke,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueFacts {
    project_id: String,
    team_id: String,
    agent_id: String,
    person_id: String,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    expires_at: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaceFacts {
    receipt: SessionInputGrantReceipt,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    expires_at: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeFacts {
    receipt: SessionInputGrantReceipt,
}

/// Operator outcomes without echoing stdin, receipts, or connection secrets.
#[derive(Debug, thiserror::Error)]
enum GrantError {
    #[error("expected one matching grant document on stdin (at most {MAX_FACTS_BYTES} bytes)")]
    InvalidInput,
    #[error("grant owner requires an explicit TLS operator identity file")]
    Identity,
    #[error("could not connect to the operator NATS endpoint")]
    Connection,
    #[error("could not open the protected session input grants bucket")]
    Open,
    #[error("grant access denied")]
    Denied,
    #[error("grant not found")]
    NotFound,
    #[error("grant changed. Inspect the current record and do not retry the previous command")]
    Conflict,
    #[error("grant outcome unconfirmed. Inspect the current record and do not retry the mutation")]
    Unavailable,
    #[error("grant result could not be written. Reconcile against the trusted database")]
    Receipt,
    #[error("could not verify the session input grant")]
    CheckUnavailable,
}

impl From<TeamServiceError> for GrantError {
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
            let _ = write_failure(io::stderr().lock(), &error);
            ExitCode::FAILURE
        }
    }
}

fn write_failure(mut output: impl Write, error: &GrantError) -> io::Result<()> {
    writeln!(output, "team-review-grant failed: {error}")
}

async fn run(options: Options) -> Result<(), GrantError> {
    if !exact_id(&options.tenant) {
        return Err(GrantError::InvalidInput);
    }
    let config = load_operator_nats(&options.operator_nats_file, &SystemEnv).map_err(|_| GrantError::Identity)?;
    let input = read_facts(io::stdin().lock())?;
    let prepared = prepare(&options.tenant, options.command, &input)?;
    let js = connect(&config).await?;
    match dispatch(&js, &options.tenant, prepared).await? {
        Outcome::Receipt(receipt) => write_receipt(io::stdout().lock(), &receipt),
        Outcome::Revoked => write_revoked(io::stdout().lock()),
    }
}

enum Prepared {
    Issue(TrustedSessionInputGrant),
    Check(TrustedSessionInputGrant),
    Replace {
        receipt: SessionInputGrantReceipt,
        next: TrustedSessionInputGrant,
    },
    Revoke(SessionInputGrantReceipt),
}

enum Outcome {
    Receipt(SessionInputGrantReceipt),
    Revoked,
}

/// Parse and validate tenant-scoped facts before any NATS I/O.
fn prepare(tenant: &str, command: Command, input: &[u8]) -> Result<Prepared, GrantError> {
    match command {
        Command::Issue => {
            let grant = parse_issue(tenant, input)?;
            grant.validate()?;
            Ok(Prepared::Issue(grant))
        }
        Command::Check => Ok(Prepared::Check(parse_issue(tenant, input)?)),
        Command::Replace => {
            let ReplaceFacts { receipt, expires_at } = parse_json(input)?;
            ensure_receipt_tenant(tenant, &receipt)?;
            let next = grant_from_receipt(&receipt, expires_at);
            next.validate()?;
            Ok(Prepared::Replace { receipt, next })
        }
        Command::Revoke => {
            let RevokeFacts { receipt } = parse_json(input)?;
            ensure_receipt_tenant(tenant, &receipt)?;
            Ok(Prepared::Revoke(receipt))
        }
    }
}

async fn connect(config: &NatsConfig) -> Result<async_nats::jetstream::Context, GrantError> {
    let prefix = DottedNatsToken::new("_INBOX.teams.review-grant").map_err(|_| GrantError::Identity)?;
    let client = connect_once_with_inbox_prefix(config, config.auth.clone(), NATS_CONNECT_TIMEOUT, &prefix)
        .await
        .map_err(|_| GrantError::Connection)?;
    Ok(async_nats::jetstream::new(client))
}

async fn dispatch(
    js: &async_nats::jetstream::Context,
    tenant: &str,
    prepared: Prepared,
) -> Result<Outcome, GrantError> {
    let publisher = SessionInputGrantPublisher::open(
        js,
        TenantId {
            value: tenant.to_owned(),
        },
    )
    .await
    .map_err(|error| match error {
        TeamServiceError::InvalidInput => GrantError::InvalidInput,
        TeamServiceError::Denied => GrantError::Denied,
        _ => GrantError::Open,
    })?;

    match prepared {
        Prepared::Issue(grant) => Ok(Outcome::Receipt(publisher.issue(&grant).await?)),
        Prepared::Check(grant) => Ok(Outcome::Receipt(publisher.check(&grant).await.map_err(map_check)?)),
        Prepared::Replace { receipt, next } => Ok(Outcome::Receipt(publisher.replace(&receipt, &next).await?)),
        Prepared::Revoke(receipt) => {
            publisher.revoke(&receipt).await?;
            Ok(Outcome::Revoked)
        }
    }
}

fn map_check(error: TeamServiceError) -> GrantError {
    match GrantError::from(error) {
        GrantError::Unavailable => GrantError::CheckUnavailable,
        error => error,
    }
}

fn write_receipt(mut output: impl Write, receipt: &SessionInputGrantReceipt) -> Result<(), GrantError> {
    serde_json::to_writer(&mut output, receipt).map_err(|_| GrantError::Receipt)?;
    writeln!(output)
        .and_then(|()| output.flush())
        .map_err(|_| GrantError::Receipt)
}

fn write_revoked(mut output: impl Write) -> Result<(), GrantError> {
    writeln!(output, "{{\"status\":\"revoked\"}}")
        .and_then(|()| output.flush())
        .map_err(|_| GrantError::Receipt)
}

fn read_facts(input: impl Read) -> Result<Vec<u8>, GrantError> {
    let mut bytes = Vec::new();
    let size = input
        .take(MAX_FACTS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| GrantError::InvalidInput)?;
    if size as u64 > MAX_FACTS_BYTES || bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(GrantError::InvalidInput);
    }
    Ok(bytes)
}

fn parse_json<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, GrantError> {
    serde_json::from_slice(bytes).map_err(|_| GrantError::InvalidInput)
}

fn parse_issue(tenant: &str, bytes: &[u8]) -> Result<TrustedSessionInputGrant, GrantError> {
    let facts: IssueFacts = parse_json(bytes)?;
    let grant = TrustedSessionInputGrant {
        tenant_id: tenant.to_owned(),
        project_id: facts.project_id,
        team_id: facts.team_id,
        agent_id: facts.agent_id,
        person_id: facts.person_id,
        expires_at: facts.expires_at,
    };
    ensure_grant_ids(&grant)?;
    Ok(grant)
}

fn grant_from_receipt(receipt: &SessionInputGrantReceipt, expires_at: u64) -> TrustedSessionInputGrant {
    TrustedSessionInputGrant {
        tenant_id: receipt.tenant_id().to_owned(),
        project_id: receipt.project_id().to_owned(),
        team_id: receipt.team_id().to_owned(),
        agent_id: receipt.agent_id().to_owned(),
        person_id: receipt.person_id().to_owned(),
        expires_at,
    }
}

fn ensure_receipt_tenant(tenant: &str, receipt: &SessionInputGrantReceipt) -> Result<(), GrantError> {
    if receipt.tenant_id() != tenant {
        return Err(GrantError::Denied);
    }
    if receipt.revision() == 0 {
        return Err(GrantError::InvalidInput);
    }
    ensure_grant_ids(&grant_from_receipt(receipt, receipt.expires_at()))
}

fn ensure_grant_ids(grant: &TrustedSessionInputGrant) -> Result<(), GrantError> {
    if !exact_id(&grant.tenant_id)
        || !exact_id(&grant.project_id)
        || !exact_id(&grant.team_id)
        || !exact_id(&grant.agent_id)
        || !exact_id(&grant.person_id)
        || grant.expires_at == 0
    {
        return Err(GrantError::InvalidInput);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
