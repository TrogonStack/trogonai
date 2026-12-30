//! Resolve one operator NATS identity the way Session approval does.
//!
//! Explicit `tls://host:port`, absolute credentials or client certificates,
//! optional absolute CA. Never inherits ambient `NATS_*` authority.

use std::path::Path;

use trogon_nats::constants::ENV_NATS_TLS_DISABLED;
use trogon_nats::{ClientCertificate, Location, NatsAuth, NatsConfig, NatsTls};
use trogon_std::env::{ReadEnv, SystemEnv};
use url::Url;

use super::error::HandoffJournalConfigError;
use super::wire::NatsIdentityWire;

enum Identity<'a> {
    Credentials(&'a Path),
    MutualTls { cert: &'a Path, key: &'a Path },
}

pub(super) fn resolve_identity(
    role: &'static str,
    wire: &NatsIdentityWire,
) -> Result<NatsConfig, HandoffJournalConfigError> {
    refuse_ambient_tls_disabled()?;
    let identity = match (&wire.creds, &wire.client_cert, &wire.client_key) {
        (Some(creds), None, None) => Identity::Credentials(absolute_file(role, Path::new(creds))?),
        (None, Some(cert), Some(key)) => Identity::MutualTls {
            cert: absolute_file(role, Path::new(cert))?,
            key: absolute_file(role, Path::new(key))?,
        },
        _ => return Err(HandoffJournalConfigError::InvalidIdentity { role }),
    };
    let server = broker_server(role, &wire.url)?;
    let file = |path: &Path| Location::Path(path.to_path_buf());
    let (auth, client_cert) = match identity {
        Identity::Credentials(path) => (NatsAuth::Credentials(file(path)), None),
        Identity::MutualTls { cert, key } => (
            NatsAuth::None,
            Some(ClientCertificate {
                cert: file(cert),
                key: file(key),
            }),
        ),
    };
    let ca = match wire.ca.as_deref() {
        Some(path) => Some(file(absolute_file(role, Path::new(path))?)),
        None => None,
    };
    let tls = NatsTls::Enabled { ca, client_cert };
    let config = NatsConfig::new(vec![server], auth).with_tls(tls);
    crate::operator::validate_nats_security(&config)
        .map_err(|_| HandoffJournalConfigError::InvalidIdentity { role })?;
    Ok(config)
}

fn refuse_ambient_tls_disabled() -> Result<(), HandoffJournalConfigError> {
    match SystemEnv.var_os(ENV_NATS_TLS_DISABLED).as_deref() {
        Some(value) if !value.is_empty() => Err(HandoffJournalConfigError::TlsDisabled),
        _ => Ok(()),
    }
}

fn broker_server(role: &'static str, raw: &str) -> Result<String, HandoffJournalConfigError> {
    if raw.is_empty() || raw.contains(',') {
        return Err(HandoffJournalConfigError::InvalidIdentity { role });
    }
    let parsed = Url::parse(raw).map_err(|_| HandoffJournalConfigError::InvalidIdentity { role })?;
    if parsed.scheme() != "tls"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !(parsed.path().is_empty() || parsed.path() == "/")
        || parsed.cannot_be_a_base()
    {
        return Err(HandoffJournalConfigError::InvalidIdentity { role });
    }
    let host = parsed
        .host()
        .ok_or(HandoffJournalConfigError::InvalidIdentity { role })?;
    let port = parsed
        .port()
        .ok_or(HandoffJournalConfigError::InvalidIdentity { role })?;
    let server = format!("tls://{host}:{port}");
    if port == 0 || raw != server {
        return Err(HandoffJournalConfigError::InvalidIdentity { role });
    }
    Ok(server)
}

fn absolute_file<'a>(role: &'static str, path: &'a Path) -> Result<&'a Path, HandoffJournalConfigError> {
    if !path.is_absolute() || path.components().any(|part| part == std::path::Component::ParentDir) {
        return Err(HandoffJournalConfigError::InvalidIdentity { role });
    }
    Ok(path)
}

#[cfg(test)]
pub(super) fn broker_server_for_test(raw: &str) -> Result<String, HandoffJournalConfigError> {
    broker_server("test", raw)
}
