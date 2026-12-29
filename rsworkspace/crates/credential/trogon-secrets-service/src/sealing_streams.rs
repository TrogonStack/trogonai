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
use trogon_key_custody::{
    EnsureSealingStreamError, ensure_sealing_streams, sealing_data_keys_stream_name,
    sealing_key_invalidations_stream_name,
};
use trogon_std::env::SystemEnv;

use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::operator_nats::{OperatorNatsError, load_operator_nats};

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

impl From<OperatorNatsError> for SealingStreamsProvisioningError {
    fn from(error: OperatorNatsError) -> Self {
        match error {
            OperatorNatsError::Read(error) => Self::Read(error),
            OperatorNatsError::Parse => Self::Parse,
            OperatorNatsError::MissingNatsServer => Self::MissingNatsServer,
            OperatorNatsError::Authority => Self::Authority,
        }
    }
}

#[cfg(test)]
mod tests;
