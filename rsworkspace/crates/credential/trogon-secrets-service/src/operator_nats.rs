//! Shared operator NATS identity loading for maintenance commands.
//!
//! Operator commands never inherit release-service auth from `--config`,
//! ambient `NATS_*` variables, or the global `--nats-*` flags. They require an
//! explicit TOML file with a `tls://` URL, an absolute credentials-file path,
//! and an optional absolute CA path.

use serde::Deserialize;
use trogon_nats::{Location, NatsAuth, NatsConfig, NatsTls};
use trogon_std::env::ReadEnv;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorNatsWire {
    url: String,
    creds: String,
    ca: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum OperatorNatsError {
    #[error("could not read the operator NATS file")]
    Read(#[source] std::io::Error),
    #[error("invalid operator NATS file")]
    Parse,
    #[error("operator NATS requires an explicit NATS endpoint")]
    MissingNatsServer,
    #[error("operator NATS requires authenticated TLS credentials")]
    Authority,
}

pub(crate) fn load_operator_nats(path: &std::path::Path, env: &impl ReadEnv) -> Result<NatsConfig, OperatorNatsError> {
    let input = std::fs::read_to_string(path).map_err(OperatorNatsError::Read)?;
    let wire: OperatorNatsWire = toml::from_str(&input).map_err(|_| OperatorNatsError::Parse)?;
    operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), env)
}

/// Builds operator NATS config from the command's own file only.
///
/// Refuses empty servers, credentials that are not a credentials-file path,
/// TLS disabled by ambient `NATS_TLS_DISABLED`, and any unauthenticated
/// connection. Does not read release-service NATS settings from the
/// environment or a service config file.
pub(crate) fn operator_nats<E: ReadEnv>(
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

#[cfg(test)]
mod tests;
