//! Publish one owner's independent decision. The broker enforces the role.
//! Session readers still have to resolve their own inputs and watch the grant.

mod constants;
mod pins;
mod transport;

#[cfg(test)]
mod broker_tests;
#[cfg(test)]
mod tests;

use std::io::{self, Read, Write};
use std::path::PathBuf;

use trogon_model_access::provider_connection::validation::session::{ApprovalRole, AttemptApprovals, GrantError};
use trogon_secrets_client::TenantAccount;

use constants::MAX_DECISION_BYTES;
use pins::Decision;

#[derive(clap::Args, Debug)]
pub(crate) struct Connection {
    /// Public tenant account key. Must match the decision and the protected stream.
    #[arg(long)]
    tenant: String,
    /// One explicit tls://host:port without credentials.
    #[arg(long)]
    nats_url: String,
    /// Absolute path to a NATS credentials file for this identity.
    #[arg(long, required_unless_present = "client_cert", conflicts_with_all = ["client_cert", "client_key"])]
    creds: Option<PathBuf>,
    /// Absolute path to the client's mTLS certificate.
    #[arg(long, requires = "client_key")]
    client_cert: Option<PathBuf>,
    /// Absolute path to the matching private key.
    #[arg(long, requires = "client_cert")]
    client_key: Option<PathBuf>,
    /// Absolute path to the broker CA if it is not in the default trust store.
    #[arg(long)]
    ca: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
pub(crate) struct Args {
    #[command(flatten)]
    connection: Connection,
    /// The independently authenticated publisher's role.
    #[arg(long, value_enum)]
    role: Publisher,
    #[command(subcommand)]
    action: Action,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Publisher {
    Launch,
    Primary,
    Source,
    Scheduler,
    Turn,
    ExitObserver,
}

impl From<Publisher> for ApprovalRole {
    fn from(value: Publisher) -> Self {
        match value {
            Publisher::Launch => Self::Launch,
            Publisher::Primary => Self::Primary,
            Publisher::Source => Self::Source,
            Publisher::Scheduler => Self::Scheduler,
            Publisher::Turn => Self::Turn,
            Publisher::ExitObserver => Self::ExitObserver,
        }
    }
}

#[derive(Clone, Copy, Debug, clap::Subcommand)]
enum Action {
    /// Approve once. An identical retry recovers the original grant revision.
    Approve {
        /// Absolute Unix time in milliseconds. Keep this unchanged on retry.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        expires_at_ms: u64,
    },
    /// Irreversibly withdraw the matching grant.
    Revoke {
        /// Revision returned by approve.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        revision: u64,
    },
}

#[derive(thiserror::Error)]
pub(crate) enum SessionApprovalError {
    #[error("expected one matching Session decision on stdin (at most 256 KiB)")]
    InvalidInput,
    #[error("expected matching launch and primary records for one Session attempt (at most 256 KiB)")]
    InvalidWorker,
    #[error("expected one managed Session assignment with three matching source grants (at most 256 KiB)")]
    InvalidAssignment,
    #[error("expected sender and recipient Session assignments with distinct keys (at most 256 KiB)")]
    InvalidHandoff,
    #[error("could not write the worker approval check result")]
    CheckOutput,
    #[error("invalid tenant account")]
    InvalidTenant,
    #[error("provide an explicit TLS endpoint and a dedicated approval identity")]
    InvalidIdentity,
    #[error("could not connect to the approval broker")]
    Connection,
    #[error("could not open the protected tenant approval history")]
    History,
    #[error("the approval expired")]
    Expired,
    #[error("the grant has already been withdrawn")]
    Withdrawn,
    #[error("the decision, expiry or grant revision does not match")]
    Refused,
    #[error("approval outcome unconfirmed. Reconcile using only the original decision and arguments")]
    Unconfirmed,
    #[error("approval committed but receipt output failed. Reconcile the original decision")]
    Receipt,
}

// main returns Result, so its default termination handler formats Debug.
impl std::fmt::Debug for SessionApprovalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl From<GrantError> for SessionApprovalError {
    fn from(error: GrantError) -> Self {
        match error {
            GrantError::Unavailable | GrantError::ClaimUnconfirmed | GrantError::Route(_) => Self::Unconfirmed,
            GrantError::Revoked => Self::Withdrawn,
            GrantError::Expired => Self::Expired,
            GrantError::Denied
            | GrantError::Proof
            | GrantError::Request
            | GrantError::Replay
            | GrantError::Exhausted => Self::Refused,
        }
    }
}

fn read_decision(
    input: impl Read,
    tenant: &TenantAccount,
    role: ApprovalRole,
) -> Result<Decision, SessionApprovalError> {
    let bytes = read_record(input).map_err(|_| SessionApprovalError::InvalidInput)?;
    pins::parse(&bytes, tenant, role)
}

fn read_record(input: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let size = input.take(MAX_DECISION_BYTES + 1).read_to_end(&mut bytes)?;
    if size as u64 > MAX_DECISION_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

/// A point-in-time check. Only a running owner can retain the two watches
/// and verify the authenticated Ready record before dispatch.
pub(crate) async fn check_worker(connection: Connection) -> Result<(), SessionApprovalError> {
    let tenant = TenantAccount::parse(&connection.tenant).map_err(|_| SessionApprovalError::InvalidTenant)?;
    let bytes = read_record(io::stdin().lock()).map_err(|_| SessionApprovalError::InvalidWorker)?;
    let (launch, primary) = pins::parse_worker(&bytes, &tenant).map_err(|_| SessionApprovalError::InvalidWorker)?;
    let reader = transport::open_reader(&connection, &tenant).await?;
    let _watches = reader.watch_worker(launch, primary).await?;
    report_live()
}

/// Check the owner-supplied inventory for one side of a handoff without
/// opening the Session, installing a guest or publishing decisions.
pub(crate) async fn check_assignment(connection: Connection) -> Result<(), SessionApprovalError> {
    let tenant = TenantAccount::parse(&connection.tenant).map_err(|_| SessionApprovalError::InvalidTenant)?;
    let bytes = read_record(io::stdin().lock()).map_err(|_| SessionApprovalError::InvalidAssignment)?;
    let (pins, outcome_writer) =
        pins::parse_assignment(&bytes, &tenant).map_err(|_| SessionApprovalError::InvalidAssignment)?;
    let reader = transport::open_reader(&connection, &tenant).await?;
    reader.check_assignment(pins, &outcome_writer).await?;
    report_live()
}

/// Check both sides of a managed handoff from owner inventory without
/// opening either Session, installing a guest or publishing decisions.
pub(crate) async fn check_handoff(connection: Connection) -> Result<(), SessionApprovalError> {
    let tenant = TenantAccount::parse(&connection.tenant).map_err(|_| SessionApprovalError::InvalidTenant)?;
    let bytes = read_record(io::stdin().lock()).map_err(|_| SessionApprovalError::InvalidHandoff)?;
    let (sender, recipient) = pins::parse_handoff(&bytes, &tenant).map_err(|_| SessionApprovalError::InvalidHandoff)?;
    let reader = transport::open_reader(&connection, &tenant).await?;
    reader.check_handoff(sender, recipient).await?;
    report_live()
}

fn report_live() -> Result<(), SessionApprovalError> {
    let mut output = io::stdout().lock();
    output
        .write_all(b"{\"approvals\":\"live\"}\n")
        .and_then(|()| output.flush())
        .map_err(|_| SessionApprovalError::CheckOutput)
}

pub(crate) async fn run(args: Args) -> Result<(), SessionApprovalError> {
    let tenant = TenantAccount::parse(&args.connection.tenant).map_err(|_| SessionApprovalError::InvalidTenant)?;
    let role = ApprovalRole::from(args.role);
    let decision = read_decision(io::stdin().lock(), &tenant, role)?;
    let approvals = transport::open_publisher(&args.connection, &tenant, role).await?;
    let revision = apply(&approvals, &decision, args.action).await?;
    let action = match args.action {
        Action::Approve { .. } => "approved",
        Action::Revoke { .. } => "revoked",
    };
    let mut output = io::stdout().lock();
    writeln!(output, "{{\"action\":\"{action}\",\"revision\":{revision}}}")
        .and_then(|()| output.flush())
        .map_err(|_| SessionApprovalError::Receipt)
}

/// The receipt always identifies the original approval, even after withdrawal.
async fn apply(history: &AttemptApprovals, decision: &Decision, action: Action) -> Result<u64, SessionApprovalError> {
    match action {
        Action::Approve { expires_at_ms } => Ok(match decision {
            Decision::Launch(pins) => history.approve_launch(pins, expires_at_ms).await?,
            Decision::Primary(pins) => history.approve_primary(pins, expires_at_ms).await?,
            Decision::Source(pins) => history.approve_source(pins, expires_at_ms).await?,
            Decision::Turn(pins) => history.approve_turn(pins, expires_at_ms).await?,
            Decision::Start(pins) => history.approve_start(pins, expires_at_ms).await?,
            Decision::End(pins) => history.approve_end(pins, expires_at_ms).await?,
            Decision::RecoveredExit(pins) => history.approve_recovered_exit(pins, expires_at_ms).await?,
        }),
        Action::Revoke { revision } => {
            match decision {
                Decision::Launch(pins) => history.revoke_launch(pins, revision).await?,
                Decision::Primary(pins) => history.revoke_primary(pins, revision).await?,
                Decision::Source(pins) => history.revoke_source(pins, revision).await?,
                Decision::Turn(pins) => history.revoke_turn(pins, revision).await?,
                Decision::Start(pins) => history.revoke_start(pins, revision).await?,
                Decision::End(pins) => history.revoke_end(pins, revision).await?,
                Decision::RecoveredExit(pins) => history.revoke_recovered_exit(pins, revision).await?,
            }
            Ok(revision)
        }
    }
}
