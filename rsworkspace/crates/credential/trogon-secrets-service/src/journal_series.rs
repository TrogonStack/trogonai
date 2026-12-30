//! Explicit operator command for the first provider-journal sealing generation.
//!
//! Runtime serve and broker prepare never initialize a journal series. This
//! command is the only secrets-service path that calls
//! [`JournalGenerationRegistry::initialize`](trogon_key_custody::journal_generation::JournalGenerationRegistry::initialize)
//! for a new series. It reuses the validated operator TLS loader for registry
//! and invalidation writes, a separate history-reader identity for retained
//! proof, the broker Key Custody data plane, an explicit authenticated tenant,
//! an exact journal store, series-bound first-creation confirmation, and the
//! independent restore fence compared before and after the create. Operator,
//! history and release NATS identities must not overlap.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Subcommand;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_sealing::SeriesId;
use trogon_std::env::SystemEnv;
use trogon_std::fs::SystemFs;

use crate::broker::startup::{BrokerStartupError, JournalSeriesOperatorError, prepare};
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::operator_nats::{OperatorNatsError, load_operator_nats};
use crate::session_lease_boot::identity::overlap;
use crate::{ReleaseSources, ServiceArgs, ServiceConfig, TenantAccount};

/// Operator maintenance for a new sealed-from-creation provider journal series.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum JournalSeriesCommand {
    /// Creates generation 1 only when registry, history and restore proofs agree.
    Initialize {
        /// Operator NATS identity file for SEALING_DATA_KEYS and
        /// SEALING_KEY_INVALIDATIONS. Required; never inherited from release
        /// config. Retained journal history is read through
        /// `--history-nats-file`, not this identity.
        #[arg(long)]
        operator_nats_file: PathBuf,
        /// Independent JetStream identity limited to retained history proof on
        /// the pinned journal store. Required; never inherited from release
        /// config or the operator file.
        #[arg(long)]
        history_nats_file: PathBuf,
        /// Explicit authenticated tenant account public key.
        #[arg(long)]
        tenant: String,
        /// Exact journal store stream name:
        /// `PROVIDER_PRIMARY_COMPLETIONS` or `PROVIDER_SENDER_RECOVERIES`.
        #[arg(long)]
        store: String,
        /// Exact series confirmation: `{tenant}.{store}`. Required; the
        /// command refuses any other value, including the sibling journal.
        #[arg(long)]
        confirm_first_creation: String,
    },
}

impl JournalSeriesCommand {
    /// Resolves broker authorities from `--config`, attests the restore fence,
    /// and initializes generation 1 for the explicit tenant and store only.
    pub async fn run(&self, args: &ServiceArgs) -> Result<String, JournalSeriesCommandError> {
        match self {
            Self::Initialize {
                operator_nats_file,
                history_nats_file,
                tenant,
                store,
                confirm_first_creation,
            } => {
                let tenant = TenantAccount::parse(tenant).map_err(|_| JournalSeriesCommandError::Tenant)?;
                let store = parse_store(store)?;
                let confirm_first_creation = confirm_first_creation
                    .parse::<SeriesId>()
                    .map_err(|_| JournalSeriesCommandError::Confirmation)?;
                if confirm_first_creation.tenant().as_str() != tenant.as_str()
                    || !matches!(
                        confirm_first_creation.store(),
                        trogon_sealing::StoreName::Stream(stream) if stream.as_str() == store.as_str()
                    )
                {
                    return Err(JournalSeriesCommandError::Confirmation);
                }

                let config = ServiceConfig::resolve(args, &SystemEnv, &SystemFs)
                    .map_err(|_| JournalSeriesCommandError::Configuration)?;
                if !config.broker.enabled {
                    return Err(JournalSeriesCommandError::BrokerDisabled);
                }
                let sources = ReleaseSources::load(&config, &SystemEnv, &Arc::new(SystemFs))
                    .map_err(|_| JournalSeriesCommandError::Configuration)?;

                let operator = load_operator_nats(operator_nats_file, &SystemEnv)?;
                let history = load_operator_nats(history_nats_file, &SystemEnv)?;
                if overlap(&operator, &history) || overlap(&operator, &config.nats) || overlap(&history, &config.nats) {
                    return Err(JournalSeriesCommandError::SharedIdentity);
                }

                let broker = prepare(&config, &sources).await.map_err(map_prepare_error)?;
                let startup = broker
                    .connector_startup()
                    .map_err(|error| JournalSeriesCommandError::Operator(error.into()))?;

                let operator_js = trogon_nats::connect(&operator, NATS_CONNECT_TIMEOUT)
                    .await
                    .map(async_nats::jetstream::new)
                    .map_err(|_| JournalSeriesCommandError::OperatorConnect)?;
                let history_js = trogon_nats::connect(&history, NATS_CONNECT_TIMEOUT)
                    .await
                    .map(async_nats::jetstream::new)
                    .map_err(|_| JournalSeriesCommandError::HistoryConnect)?;

                startup
                    .initialize_new_journal_series(
                        &tenant,
                        store,
                        &confirm_first_creation,
                        operator_js,
                        history_js,
                        Arc::new(SystemFs),
                    )
                    .await
                    .map_err(JournalSeriesCommandError::Operator)?;

                Ok(format!(
                    "Initialized first journal sealing generation for series {} on store {}",
                    confirm_first_creation,
                    store.as_str()
                ))
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JournalSeriesCommandError {
    #[error("could not resolve the secrets-service configuration required for journal series initialization")]
    Configuration,
    #[error("journal series initialization requires the credential broker to be enabled")]
    BrokerDisabled,
    #[error("journal series initialization requires an authenticated account tenant")]
    Tenant,
    #[error("journal series initialization requires PROVIDER_PRIMARY_COMPLETIONS or PROVIDER_SENDER_RECOVERIES")]
    Store,
    #[error("journal series initialization requires confirming the exact {{tenant}}.{{store}} series")]
    Confirmation,
    #[error(
        "journal series initialization requires operator, history, and release NATS identities that do not overlap"
    )]
    SharedIdentity,
    #[error(transparent)]
    OperatorNats(#[from] OperatorNatsError),
    #[error("could not connect to the operator NATS endpoint")]
    OperatorConnect,
    #[error("could not connect to the journal history NATS endpoint")]
    HistoryConnect,
    #[error(transparent)]
    Operator(#[from] JournalSeriesOperatorError),
}

fn parse_store(raw: &str) -> Result<JournalStore, JournalSeriesCommandError> {
    if raw == JournalStore::PrimaryCompletions.as_str() {
        Ok(JournalStore::PrimaryCompletions)
    } else if raw == JournalStore::SenderRecoveries.as_str() {
        Ok(JournalStore::SenderRecoveries)
    } else {
        Err(JournalSeriesCommandError::Store)
    }
}

fn map_prepare_error(error: BrokerStartupError) -> JournalSeriesCommandError {
    match error {
        BrokerStartupError::RestoreFence(error) => {
            JournalSeriesCommandError::Operator(JournalSeriesOperatorError::RestoreFence(error))
        }
        other => JournalSeriesCommandError::Operator(JournalSeriesOperatorError::Broker(other)),
    }
}

#[cfg(test)]
mod tests;
