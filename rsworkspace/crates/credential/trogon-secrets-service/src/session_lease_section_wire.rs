use serde::Deserialize;

/// The `[session_lease]` section as written.
///
/// Grants stay inline in the service configuration. The section never names a
/// secret, a private key, or a separate coordination file.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SessionLeaseSectionWire {
    pub(crate) enabled: Option<bool>,
    pub(crate) tenant: Option<String>,
    pub(crate) capacity: Option<usize>,
    pub(crate) grants: Vec<SessionLeaseGrantWire>,
}

/// One explicit Session lease scope grant as written.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionLeaseGrantWire {
    pub(crate) service: String,
    pub(crate) operation: String,
}
