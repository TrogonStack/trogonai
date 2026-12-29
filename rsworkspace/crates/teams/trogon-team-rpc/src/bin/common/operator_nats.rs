//! Explicit TLS operator NATS identity for hierarchy-owner binaries.
//!
//! Parses an operator-supplied TOML file only. Never reads Team host or ambient
//! `NATS_URL` / `NATS_CREDS` / `NATS_CA` as authority, and refuses a nonempty
//! `NATS_TLS_DISABLED`.

use std::path::Path;

use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use trogon_nats::{Location, NatsAuth, NatsConfig, NatsTls};
use trogon_std::env::ReadEnv;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorNatsWire {
    pub url: String,
    pub creds: String,
    pub ca: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum OperatorNatsError {
    #[error("could not read the operator NATS file")]
    Read(#[source] std::io::Error),
    #[error("invalid operator NATS file")]
    Parse,
    #[error("hierarchy owner requires an explicit NATS endpoint")]
    MissingNatsServer,
    #[error("hierarchy owner requires authenticated TLS operator NATS credentials")]
    Authority,
}

pub fn load_operator_nats(path: &Path, env: &impl ReadEnv) -> Result<NatsConfig, OperatorNatsError> {
    let input = std::fs::read_to_string(path).map_err(OperatorNatsError::Read)?;
    let wire: OperatorNatsWire = toml::from_str(&input).map_err(|_| OperatorNatsError::Parse)?;
    operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), env)
}

/// Builds operator NATS config from the command's own file only.
///
/// Refuses empty servers, credentials that are not a credentials-file path,
/// TLS disabled by ambient `NATS_TLS_DISABLED`, and any unauthenticated
/// connection. Does not read Team host or ambient `NATS_URL` / `NATS_CREDS`
/// as authority.
pub fn operator_nats<E: ReadEnv>(
    url: &str,
    creds: &str,
    ca: Option<&str>,
    env: &E,
) -> Result<NatsConfig, OperatorNatsError> {
    if url.split(',').any(|server| server.trim().is_empty()) {
        return Err(OperatorNatsError::MissingNatsServer);
    }
    let servers: Vec<_> = url.split(',').map(str::trim).map(str::to_owned).collect();
    if servers
        .iter()
        .any(|server| server.contains(['@', '?', '#']) || !server.starts_with("tls://"))
        || env.var("NATS_TLS_DISABLED").is_ok_and(|value| !value.is_empty())
    {
        return Err(OperatorNatsError::Authority);
    }
    let file = |value: &str| match Location::parse(value) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(OperatorNatsError::Authority),
    };
    Ok(NatsConfig {
        servers,
        auth: NatsAuth::Credentials(file(creds)?),
        tls: Ok(NatsTls::Enabled {
            ca: ca.map(file).transpose()?,
            client_cert: None,
        }),
    })
}

pub fn exact_id(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}

pub fn ensure_resource_name(label: &str, value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control),
        "{label} must be a non-empty name without leading/trailing whitespace or control characters"
    );
    Ok(())
}

pub fn ensure_subject_prefix(value: &str) -> Result<()> {
    ensure_resource_name("subject-prefix", value)?;
    if value.contains(['*', '>']) {
        bail!("subject-prefix must be a concrete prefix without NATS wildcards");
    }
    Ok(())
}

#[cfg(test)]
#[path = "operator_nats_tests.rs"]
mod tests;
