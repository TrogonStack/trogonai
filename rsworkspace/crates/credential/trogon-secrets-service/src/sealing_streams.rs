//! Explicit operator provisioning for the protected sealing JetStream streams.
//!
//! Runtime release startup never creates these streams. This command is the
//! only secrets-service path that calls
//! [`trogon_key_custody::ensure_sealing_streams`]: create when absent, validate
//! an existing stream only, and refuse an incompatible profile. It takes an
//! operator NATS identity from `--operator-nats-file` and never inherits
//! release-service auth from `--config`, ambient `NATS_*` variables, or the
//! global `--nats-*` flags.

use std::num::NonZeroUsize;
use std::path::PathBuf;

use clap::Subcommand;
use serde::Deserialize;
use trogon_key_custody::{
    EnsureSealingStreamError, ensure_sealing_streams, sealing_data_keys_stream_name,
    sealing_key_invalidations_stream_name,
};
use trogon_nats::{Location, NatsAuth, NatsConfig, NatsTls};
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::constants::NATS_CONNECT_TIMEOUT;

/// Operator maintenance for the protected sealing KV streams.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum SealingStreamsCommand {
    /// Creates both protected sealing streams when absent, or validates them.
    Provision {
        /// Operator NATS identity file. Required; never inherited from release config.
        #[arg(long)]
        operator_nats_file: PathBuf,
        /// Replicas both streams must keep (minimum 3; default 3).
        #[arg(long, default_value_t = 3)]
        replicas: usize,
    },
}

impl SealingStreamsCommand {
    /// Authenticates with the explicit operator NATS identity and provisions both streams.
    pub async fn run(self) -> Result<String, SealingStreamsProvisioningError> {
        match self {
            Self::Provision {
                operator_nats_file,
                replicas,
            } => {
                let replicas = NonZeroUsize::new(replicas)
                    .filter(|replicas| replicas.get() >= 3)
                    .ok_or(SealingStreamsProvisioningError::Replicas)?;
                let config = load_operator_nats(&operator_nats_file, &SystemEnv)?;
                let client = trogon_nats::connect(&config, NATS_CONNECT_TIMEOUT)
                    .await
                    .map_err(|_| SealingStreamsProvisioningError::Connect)?;
                ensure_sealing_streams(&async_nats::jetstream::new(client), replicas).await?;
                Ok(format!(
                    "Protected sealing streams ready: {}, {}",
                    sealing_data_keys_stream_name(),
                    sealing_key_invalidations_stream_name()
                ))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorNatsWire {
    url: String,
    creds: String,
    ca: Option<String>,
}

fn load_operator_nats(
    path: &std::path::Path,
    env: &impl ReadEnv,
) -> Result<NatsConfig, SealingStreamsProvisioningError> {
    let input = std::fs::read_to_string(path).map_err(SealingStreamsProvisioningError::Read)?;
    let wire: OperatorNatsWire = toml::from_str(&input).map_err(|_| SealingStreamsProvisioningError::Parse)?;
    operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), env)
}

/// Builds operator NATS config from the command's own file only.
///
/// Refuses empty servers, credentials that are not a credentials-file path,
/// TLS disabled by ambient `NATS_TLS_DISABLED`, and any unauthenticated
/// connection. Does not read release-service NATS settings from the
/// environment or a service config file.
fn operator_nats<E: ReadEnv>(
    url: &str,
    creds: &str,
    ca: Option<&str>,
    env: &E,
) -> Result<NatsConfig, SealingStreamsProvisioningError> {
    if url.split(',').any(|server| server.trim().is_empty()) {
        return Err(SealingStreamsProvisioningError::MissingNatsServer);
    }
    let servers: Vec<_> = url.split(',').map(str::trim).map(str::to_owned).collect();
    if servers
        .iter()
        .any(|server| server.contains(['@', '?', '#']) || !server.starts_with("tls://"))
        || env.var("NATS_TLS_DISABLED").is_ok_and(|value| !value.is_empty())
    {
        return Err(SealingStreamsProvisioningError::Authority);
    }
    let file = |value: &str| match Location::parse(value) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(SealingStreamsProvisioningError::Authority),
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

#[derive(Debug, thiserror::Error)]
pub enum SealingStreamsProvisioningError {
    #[error("could not read the operator NATS file")]
    Read(#[source] std::io::Error),
    #[error("invalid operator NATS file")]
    Parse,
    #[error("sealing stream provisioning requires an explicit NATS endpoint")]
    MissingNatsServer,
    #[error("sealing stream provisioning requires authenticated TLS operator NATS credentials")]
    Authority,
    #[error("sealing stream provisioning requires at least 3 replicas")]
    Replicas,
    #[error("could not connect to the operator NATS endpoint")]
    Connect,
    #[error(transparent)]
    Ensure(#[from] EnsureSealingStreamError),
}

#[cfg(test)]
mod tests;
