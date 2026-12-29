//! Explicit operator command for the first Session sealing generation.
//!
//! Runtime serve and broker prepare never initialize a Session series. This
//! command is the only secrets-service path that calls
//! [`SessionGenerationRegistry::initialize`](trogon_key_custody::session_generation::SessionGenerationRegistry::initialize)
//! for a new series. It reuses the validated operator TLS loader from
//! sealing-stream provisioning for registry and invalidation writes, the broker
//! Key Custody data plane, the configured Session history reader identity for
//! retained-history proof, an explicit authenticated tenant, series-bound
//! first-creation confirmation, registry proof, and the independent restore
//! fence compared before and after the create. The Session namespace is never
//! treated as the tenant.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Subcommand;
use trogon_nats::NatsToken;
use trogon_sealing::SeriesId;
use trogon_std::env::SystemEnv;
use trogon_std::fs::SystemFs;

use crate::broker::startup::{SessionSeriesOperatorError, prepare};
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::operator_nats::{OperatorNatsError, load_operator_nats};
use crate::session_lease_access::SESSION_EVENTS_STORE;
use crate::{ReleaseSources, ServiceArgs, ServiceConfig, TenantAccount};

/// Operator maintenance for a new sealed-from-creation Session series.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum SessionSeriesCommand {
    /// Creates generation 1 only when registry, history and restore proofs agree.
    Initialize {
        /// Operator NATS identity file for SEALING_DATA_KEYS and
        /// SEALING_KEY_INVALIDATIONS. Required; never inherited from release
        /// config. Retained SESSION_EVENTS history is read through the
        /// configured Session history reader, not this identity.
        #[arg(long)]
        operator_nats_file: PathBuf,
        /// Explicit authenticated tenant account public key. Never inferred from
        /// `--session-namespace`.
        #[arg(long)]
        tenant: String,
        /// Physical SESSION_EVENTS subject namespace. Never used as the tenant.
        #[arg(long)]
        session_namespace: String,
        /// Minimum replicas the configured Session history reader must require
        /// (1..=5; default 3). Must match `ready_session_history`.
        #[arg(long, default_value_t = 3)]
        minimum_replicas: usize,
        /// Exact series confirmation: `{tenant}.SESSION_EVENTS`. Required; the
        /// command refuses any other value, including the Session namespace.
        #[arg(long)]
        confirm_first_creation: String,
    },
}

impl SessionSeriesCommand {
    /// Resolves broker authorities from `--config`, attests the restore fence,
    /// and initializes generation 1 for the explicit tenant only.
    pub async fn run(&self, args: &ServiceArgs) -> Result<String, SessionSeriesCommandError> {
        match self {
            Self::Initialize {
                operator_nats_file,
                tenant,
                session_namespace,
                minimum_replicas,
                confirm_first_creation,
            } => {
                if !(1..=5).contains(minimum_replicas) {
                    return Err(SessionSeriesCommandError::Replicas);
                }
                let tenant = TenantAccount::parse(tenant).map_err(|_| SessionSeriesCommandError::Tenant)?;
                let session_namespace =
                    NatsToken::new(session_namespace.clone()).map_err(|_| SessionSeriesCommandError::Namespace)?;
                let confirm_first_creation = confirm_first_creation
                    .parse::<SeriesId>()
                    .map_err(|_| SessionSeriesCommandError::Confirmation)?;
                if confirm_first_creation.tenant().as_str() != tenant.as_str()
                    || !matches!(
                        confirm_first_creation.store(),
                        trogon_sealing::StoreName::Stream(stream) if stream.as_str() == SESSION_EVENTS_STORE
                    )
                {
                    return Err(SessionSeriesCommandError::Confirmation);
                }

                let config = ServiceConfig::resolve(args, &SystemEnv, &SystemFs)
                    .map_err(|_| SessionSeriesCommandError::Configuration)?;
                if !config.broker.enabled {
                    return Err(SessionSeriesCommandError::BrokerDisabled);
                }
                let sources = ReleaseSources::load(&config, &SystemEnv, &Arc::new(SystemFs))
                    .map_err(|_| SessionSeriesCommandError::Configuration)?;

                let broker = prepare(&config, &sources).await.map_err(map_prepare_error)?;
                let startup = broker
                    .connector_startup()
                    .map_err(|error| SessionSeriesCommandError::Operator(error.into()))?;

                let operator = load_operator_nats(operator_nats_file, &SystemEnv)?;
                let operator_js = trogon_nats::connect(&operator, NATS_CONNECT_TIMEOUT)
                    .await
                    .map(async_nats::jetstream::new)
                    .map_err(|_| SessionSeriesCommandError::OperatorConnect)?;

                startup
                    .initialize_new_session_series(
                        &tenant,
                        &session_namespace,
                        *minimum_replicas,
                        &confirm_first_creation,
                        operator_js,
                        Arc::new(SystemFs),
                    )
                    .await
                    .map_err(SessionSeriesCommandError::Operator)?;

                Ok(format!(
                    "Initialized first Session sealing generation for series {} on SESSION_EVENTS namespace {}",
                    confirm_first_creation,
                    session_namespace.as_str()
                ))
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionSeriesCommandError {
    #[error("could not resolve the secrets-service configuration required for Session series initialization")]
    Configuration,
    #[error("Session series initialization requires the credential broker to be enabled")]
    BrokerDisabled,
    #[error("Session series initialization requires an authenticated account tenant")]
    Tenant,
    #[error("Session series initialization requires an explicit SESSION_EVENTS namespace")]
    Namespace,
    #[error("Session series initialization requires minimum_replicas in 1..=5")]
    Replicas,
    #[error("Session series initialization requires confirming the exact {{tenant}}.SESSION_EVENTS series")]
    Confirmation,
    #[error(transparent)]
    OperatorNats(#[from] OperatorNatsError),
    #[error("could not connect to the operator NATS endpoint")]
    OperatorConnect,
    #[error(transparent)]
    Operator(#[from] SessionSeriesOperatorError),
}

fn map_prepare_error(error: crate::broker::startup::BrokerStartupError) -> SessionSeriesCommandError {
    use crate::broker::startup::BrokerStartupError;
    match error {
        BrokerStartupError::RestoreFence(error) => {
            SessionSeriesCommandError::Operator(SessionSeriesOperatorError::RestoreFence(error))
        }
        other => SessionSeriesCommandError::Operator(SessionSeriesOperatorError::Broker(other)),
    }
}

#[cfg(test)]
mod tests;
