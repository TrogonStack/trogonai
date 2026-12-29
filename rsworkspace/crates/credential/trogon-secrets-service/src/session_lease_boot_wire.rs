use serde::Deserialize;

/// The Session lease boot document as written for the production binary.
///
/// Independent of [`crate::ServiceConfig`] and the grants-only
/// `[session_lease]` section. Secrets are named only as `env://` or
/// `file:///` references. Write `xkey_seed` before the NATS tables so TOML
/// does not nest it under `[monitor_nats]`.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SessionLeaseBootWire {
    pub(crate) issuer_nats: SessionLeaseNatsWire,
    pub(crate) monitor_nats: SessionLeaseNatsWire,
    pub(crate) xkey_seed: Option<String>,
}

/// One dedicated Session lease NATS identity as written.
///
/// Never inherits release `nats.*` or shared `NATS_*` defaults. Operators must
/// name every field this connection needs.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SessionLeaseNatsWire {
    pub(crate) url: Option<String>,
    pub(crate) creds: Option<String>,
    pub(crate) nkey: Option<String>,
    pub(crate) user: Option<String>,
    pub(crate) password: Option<String>,
    pub(crate) token: Option<String>,
    pub(crate) jwt: Option<String>,
    pub(crate) seed: Option<String>,
    pub(crate) tls_cert: Option<String>,
    pub(crate) tls_key: Option<String>,
    pub(crate) tls_ca: Option<String>,
}
