//! Parse and validate the nine dedicated handoff journal NATS identities.

use std::fmt;
use std::path::Path;

use trogon_nats::{NatsConfig, NatsTls};

use super::error::HandoffJournalConfigError;
use super::identity;
use super::nats::resolve_identity;
use super::wire::{HandoffJournalConfigWire, HolderConnectionsWire};

/// Resolved authenticated TLS identities for sender, recipient and recovery.
///
/// Construction is restricted to [`Self::parse`] / [`Self::load`]. Callers that
/// open storage pass the result to [`super::HandoffJournalBoot::connect`] with
/// host pins.
pub struct HandoffJournalConfig {
    pub(super) sender: HolderNats,
    pub(super) recipient: HolderNats,
    pub(super) recovery: HolderNats,
}

pub(super) struct HolderNats {
    pub(super) monitor: NatsConfig,
    pub(super) lease: NatsConfig,
    pub(super) storage: NatsConfig,
}

impl HandoffJournalConfig {
    /// Load a TOML operator document. Credential paths stay absolute; tenant
    /// and principals are not read from the file.
    pub fn load(path: &Path) -> Result<Self, HandoffJournalConfigError> {
        let document = std::fs::read_to_string(path).map_err(HandoffJournalConfigError::Read)?;
        Self::parse(&document)
    }

    pub fn parse(document: &str) -> Result<Self, HandoffJournalConfigError> {
        let wire: HandoffJournalConfigWire = toml::from_str(document).map_err(|_| HandoffJournalConfigError::Parse)?;
        Self::from_wire(wire)
    }

    fn from_wire(wire: HandoffJournalConfigWire) -> Result<Self, HandoffJournalConfigError> {
        let sender = resolve_holder("sender.monitor", "sender.lease", "sender.storage", &wire.sender)?;
        let recipient = resolve_holder(
            "recipient.monitor",
            "recipient.lease",
            "recipient.storage",
            &wire.recipient,
        )?;
        let recovery = resolve_holder("recovery.monitor", "recovery.lease", "recovery.storage", &wire.recovery)?;
        identity::require_distinct(&wire)?;
        Ok(Self {
            sender,
            recipient,
            recovery,
        })
    }
}

fn resolve_holder(
    monitor_role: &'static str,
    lease_role: &'static str,
    storage_role: &'static str,
    wire: &HolderConnectionsWire,
) -> Result<HolderNats, HandoffJournalConfigError> {
    Ok(HolderNats {
        monitor: resolve_identity(monitor_role, &wire.monitor)?,
        lease: resolve_identity(lease_role, &wire.lease)?,
        storage: resolve_identity(storage_role, &wire.storage)?,
    })
}

impl fmt::Debug for HandoffJournalConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandoffJournalConfig")
            .field("sender", &holder_debug(&self.sender))
            .field("recipient", &holder_debug(&self.recipient))
            .field("recovery", &holder_debug(&self.recovery))
            .finish()
    }
}

fn holder_debug(holder: &HolderNats) -> HolderDebug<'_> {
    HolderDebug { holder }
}

struct HolderDebug<'a> {
    holder: &'a HolderNats,
}

impl fmt::Debug for HolderDebug<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HolderNats")
            .field("monitor_auth", &self.holder.monitor.auth.description())
            .field("lease_auth", &self.holder.lease.auth.description())
            .field("storage_auth", &self.holder.storage.auth.description())
            .field("monitor_tls", &tls_debug(&self.holder.monitor.tls))
            .field("lease_tls", &tls_debug(&self.holder.lease.tls))
            .field("storage_tls", &tls_debug(&self.holder.storage.tls))
            .finish()
    }
}

fn tls_debug(tls: &Result<NatsTls, trogon_nats::TlsMisconfiguration>) -> &'static str {
    match tls {
        Ok(tls) => tls.description(),
        Err(_) => "misconfigured",
    }
}
