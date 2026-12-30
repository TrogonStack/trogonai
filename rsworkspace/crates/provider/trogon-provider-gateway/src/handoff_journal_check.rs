//! Non-turn preflight for managed handoff journal holders.
//!
//! Loads the nine operator TLS identities, binds host pins, connects protected
//! storage, then opens the three monitored holders and existing streams under
//! one cancellation boundary. Never seals, reserves, or writes application
//! data. Success is reported only when every holder reaches the callback.

mod constants;

#[cfg(test)]
mod tests;

use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;

use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_model_access::provider_connection::monitored_journal::MonitoredJournalError;
use trogon_provider_gateway::handoff_journal_config::{
    HandoffJournalBoot, HandoffJournalConfig, HandoffJournalConfigError, HandoffJournalPins,
};
use trogon_secrets_client::{RuntimeService, ServiceXkey, TenantAccount};

use constants::{READY_SUMMARY, STARTUP_TIMEOUT};

/// Explicit operator pins for one managed handoff journal check.
///
/// Debug redacts every host-supplied value so clap and logs never echo them.
#[derive(clap::Args)]
pub(crate) struct Args {
    /// Operator TOML with nine dedicated authenticated TLS identities.
    #[arg(long)]
    journals: PathBuf,
    /// Tenant NATS account public key.
    #[arg(long)]
    tenant: String,
    /// Sender outcome-writer runtime service id.
    #[arg(long)]
    sender: String,
    /// Recipient outcome-writer runtime service id.
    #[arg(long)]
    recipient: String,
    /// Primary journal issuer curve public key.
    #[arg(long)]
    primary_xkey: String,
    /// Recovery journal issuer curve public key.
    #[arg(long)]
    recovery_xkey: String,
}

impl fmt::Debug for Args {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args").finish_non_exhaustive()
    }
}

/// Sanitized fail-closed outcomes for the operator journal check.
#[derive(thiserror::Error)]
pub(crate) enum HandoffJournalCheckError {
    #[error("handoff journal host pins are invalid")]
    Pins,
    #[error(transparent)]
    Config(#[from] HandoffJournalConfigError),
    #[error("handoff journal holders could not open")]
    Holders,
    #[error("handoff journal check was cancelled before the holders were ready")]
    Cancelled,
    #[error("handoff journal holders could not start within the startup deadline")]
    Timeout,
    #[error("could not write the handoff journal check result")]
    CheckOutput,
}

impl fmt::Debug for HandoffJournalCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl From<MonitoredJournalError> for HandoffJournalCheckError {
    fn from(_error: MonitoredJournalError) -> Self {
        Self::Holders
    }
}

/// Dial all nine identities and prove the three monitored holders can open.
pub(crate) async fn run(args: Args) -> Result<(), HandoffJournalCheckError> {
    let pins = pins(&args)?;
    let shutdown = CancellationToken::new();
    let started = check(args.journals, pins, shutdown.clone());
    match tokio::time::timeout(STARTUP_TIMEOUT, started).await {
        Ok(Ok(())) => report_ready(),
        Ok(Err(error)) => Err(error),
        Err(_) => {
            shutdown.cancel();
            Err(HandoffJournalCheckError::Timeout)
        }
    }
}

async fn check(
    journals: PathBuf,
    pins: HandoffJournalPins,
    shutdown: CancellationToken,
) -> Result<(), HandoffJournalCheckError> {
    let config = HandoffJournalConfig::load(&journals)?;
    let boot = HandoffJournalBoot::connect(config, pins).await?;
    let tenant = boot.tenant().clone();
    match boot.connections().run(tenant, shutdown, |_| async {}).await? {
        Some(()) => Ok(()),
        None => Err(HandoffJournalCheckError::Cancelled),
    }
}

fn pins(args: &Args) -> Result<HandoffJournalPins, HandoffJournalCheckError> {
    let tenant = TenantAccount::parse(&args.tenant).map_err(|_| HandoffJournalCheckError::Pins)?;
    let sender = runtime_service(&args.sender)?;
    let recipient = runtime_service(&args.recipient)?;
    let primary_xkey = ServiceXkey::from_public_key(&args.primary_xkey).map_err(|_| HandoffJournalCheckError::Pins)?;
    let recovery_xkey =
        ServiceXkey::from_public_key(&args.recovery_xkey).map_err(|_| HandoffJournalCheckError::Pins)?;
    let pins = HandoffJournalPins {
        tenant,
        primary_xkey,
        recovery_xkey,
        sender,
        recipient,
    };
    pins.validate().map_err(|_| HandoffJournalCheckError::Pins)?;
    Ok(pins)
}

fn runtime_service(raw: &str) -> Result<RuntimeService, HandoffJournalCheckError> {
    let id = RuntimeServiceId::new(raw).map_err(|_| HandoffJournalCheckError::Pins)?;
    RuntimeService::new(&id).map_err(|_| HandoffJournalCheckError::Pins)
}

fn report_ready() -> Result<(), HandoffJournalCheckError> {
    let mut output = io::stdout().lock();
    output
        .write_all(READY_SUMMARY)
        .and_then(|()| output.flush())
        .map_err(|_| HandoffJournalCheckError::CheckOutput)
}
