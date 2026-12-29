use serde::Deserialize;

/// The `[session_lease]` section as written.
///
/// Grants stay inline in the service configuration. An optional boot file is
/// named by path only; the section never holds a secret or private key inline.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SessionLeaseSectionWire {
    pub(crate) enabled: Option<bool>,
    pub(crate) tenant: Option<String>,
    pub(crate) capacity: Option<usize>,
    pub(crate) boot_file: Option<String>,
    pub(crate) grants: Vec<SessionLeaseGrantWire>,
}

/// One explicit Session lease scope grant as written.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionLeaseGrantWire {
    pub(crate) service: String,
    pub(crate) operation: String,
}
