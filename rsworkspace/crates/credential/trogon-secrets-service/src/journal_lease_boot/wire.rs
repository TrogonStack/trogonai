//! Operator boot document for both managed journal lease issuers.
//!
//! Independent of [`crate::ServiceConfig`], release NATS, and Session lease
//! boot material. Secrets are named only as `env://` or `file:///` references.

pub(crate) use crate::session_lease_boot_wire::SessionLeaseNatsWire as JournalLeaseNatsWire;
use serde::Deserialize;

/// The journal lease boot document as written for the production binary.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct JournalLeaseBootWire {
    pub(crate) primary_completions: JournalLeaseStoreWire,
    pub(crate) sender_recoveries: JournalLeaseStoreWire,
}

/// One managed journal store's dedicated identities, xkey, and exact grants.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct JournalLeaseStoreWire {
    pub(crate) capacity: Option<usize>,
    pub(crate) xkey_seed: Option<String>,
    pub(crate) grants: Vec<JournalLeaseGrantWire>,
    pub(crate) issuer_nats: JournalLeaseNatsWire,
    pub(crate) monitor_nats: JournalLeaseNatsWire,
    pub(crate) history_nats: JournalLeaseNatsWire,
}

/// Exact runtime service grant as written. Wildcards are refused at decode.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct JournalLeaseGrantWire {
    pub(crate) service: String,
    pub(crate) operation: String,
}
