//! Operator TOML for the nine handoff journal holder identities.
//!
//! Credential material only. Tenant and runtime principals are host pins,
//! never business state loaded from this document.

use serde::Deserialize;

/// Absolute-path TLS identity for one dedicated journal connection.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NatsIdentityWire {
    pub(super) url: String,
    pub(super) creds: Option<String>,
    pub(super) client_cert: Option<String>,
    pub(super) client_key: Option<String>,
    pub(super) ca: Option<String>,
}

/// Monitor, lease workload and protected storage for one journal holder.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HolderConnectionsWire {
    pub(super) monitor: NatsIdentityWire,
    pub(super) lease: NatsIdentityWire,
    pub(super) storage: NatsIdentityWire,
}

/// Production operator document for a fresh managed handoff's three holders.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HandoffJournalConfigWire {
    pub(super) sender: HolderConnectionsWire,
    pub(super) recipient: HolderConnectionsWire,
    pub(super) recovery: HolderConnectionsWire,
}
