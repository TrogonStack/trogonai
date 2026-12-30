//! Production composition that connects a [`JournalLeaseClient`] under a live
//! journal invalidation watch.
//!
//! Mirrors [`super::monitored_session_writer::MonitoredSessionWriter`]: open the
//! protected watch on a dedicated authenticated monitor connection, wait for
//! catch-up, bind the holder, connect the lease client with the boot-pinned
//! journal config and store-scoped inbox, keep the watch running for the
//! client's lifetime, and fail closed on watch loss. Cancellation during any
//! startup await returns `Ok(())` without detaching work or invoking the
//! lease callback.

mod bindings;
pub use bindings::JournalConnections;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use bindings::{HandoffJournalConnections, HandoffJournals};

use std::future::Future;

use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_key_custody::journal_invalidation::{
    JournalHolderWatermark, JournalInvalidationDenied, JournalInvalidationReady, JournalInvalidationReceiver,
    JournalInvalidationWatch, JournalInvalidationWatchError,
};
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_sealing::{InvalidationWatermark, SeriesId};
use trogon_secrets_client::{JournalLeaseClient, JournalLeaseClientConfig, JournalLeaseStore};
use trogon_std::time::SystemClock;

use super::constants::NATS_TIMEOUT;
use super::session_writer;

#[cfg(test)]
mod tests;

/// Why a monitored journal lease client refused to start or stopped serving.
#[derive(Debug, thiserror::Error)]
pub enum MonitoredJournalError {
    #[error("journal writer tenant, store or permission mismatch")]
    Scope,
    #[error("protected journal storage could not open")]
    Storage(#[source] super::validation::session::GrantError),
    #[error("journal lease monitor requires authenticated TLS")]
    MonitorUnauthenticated,
    #[error("journal lease connection requires authenticated TLS")]
    LeaseUnauthenticated,
    #[error("journal lease monitor could not connect")]
    MonitorConnection,
    #[error("journal lease inbox prefix is invalid")]
    Inbox,
    #[error("journal lease client could not connect")]
    LeaseConnection,
    #[error("journal invalidation monitor did not catch up before the startup deadline")]
    CatchUpTimeout,
    #[error("journal series does not match the boot-pinned lease store")]
    Series,
    #[error("journal lease client has no live invalidation watch for the series")]
    Watch,
    #[error("journal invalidation watch could not start or stopped")]
    InvalidationWatch(#[source] JournalInvalidationWatchError),
    #[error("journal invalidation authority was lost")]
    AuthorityLost,
    #[error(transparent)]
    InvalidationDenied(#[from] JournalInvalidationDenied),
}

/// Production journal lease client under a live journal invalidation holder.
pub type MonitoredJournalLeaseClient = JournalLeaseClient<async_nats::Client, SystemClock, JournalHolderWatermark>;

/// Drive a journal lease client under a live journal invalidation watch.
pub struct MonitoredJournal;

impl MonitoredJournal {
    /// Opens the invalidation watch on `monitor_nats`, waits for catch-up, connects
    /// a [`JournalLeaseClient`] with the boot-pinned `config` and live holder,
    /// then keeps the watch alive until `with_client` finishes, the watch fails
    /// closed, or `shutdown` cancels.
    ///
    /// `monitor_nats` must be a dedicated authenticated TLS monitor identity.
    /// `lease_nats` is the dedicated journal lease workload identity; lease TLS
    /// and the store-scoped inbox stay with the lease connection opened here.
    /// Cancellation during any startup await returns `Ok(())` without calling
    /// `with_client`.
    pub async fn run<F, Fut>(
        monitor_nats: &NatsConfig,
        lease_nats: &NatsConfig,
        config: JournalLeaseClientConfig,
        shutdown: CancellationToken,
        with_client: F,
    ) -> Result<(), MonitoredJournalError>
    where
        F: FnOnce(MonitoredJournalLeaseClient) -> Fut,
        Fut: Future<Output = Result<(), MonitoredJournalError>>,
    {
        Self::run_until_shutdown(monitor_nats, lease_nats, config, shutdown, with_client)
            .await
            .map(|_| ())
    }

    // Keep cancellation distinct from a delivered result for one-shot callers.
    async fn run_until_shutdown<F, Fut, T>(
        monitor_nats: &NatsConfig,
        lease_nats: &NatsConfig,
        config: JournalLeaseClientConfig,
        shutdown: CancellationToken,
        with_client: F,
    ) -> Result<Option<T>, MonitoredJournalError>
    where
        F: FnOnce(MonitoredJournalLeaseClient) -> Fut,
        Fut: Future<Output = Result<T, MonitoredJournalError>>,
    {
        require_authenticated_monitor(monitor_nats)?;
        require_authenticated_lease(lease_nats)?;
        let journal = journal_store(config.store());
        let series = series_from_config(&config)?;
        let prefix = DottedNatsToken::new("_INBOX.monitor").map_err(|_| MonitoredJournalError::MonitorConnection)?;

        let monitor_client = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(None),
            result = connect_once_with_inbox_prefix(monitor_nats, monitor_nats.auth.clone(), NATS_TIMEOUT, &prefix) => {
                result.map_err(|_| MonitoredJournalError::MonitorConnection)?
            }
        };

        let watch = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(None),
            result = JournalInvalidationWatch::bind(jetstream::new(monitor_client), journal, series.clone()) => {
                result.map_err(MonitoredJournalError::InvalidationWatch)?
            }
        };
        if watch.journal() != journal || watch.series() != &series {
            return Err(MonitoredJournalError::Series);
        }

        let mut receiver = watch.subscribe();
        let serve = async {
            let pinned = tokio::time::timeout(NATS_TIMEOUT, wait_until_ready(&mut receiver))
                .await
                .map_err(|_| MonitoredJournalError::CatchUpTimeout)??;
            let mut monitor = receiver.clone();
            let connect_and_run = async {
                let holder = receiver.holder()?;
                if receiver.authority_changed(pinned.health_generation()) {
                    return Err(MonitoredJournalError::AuthorityLost);
                }
                let client = connect_lease(lease_nats, config, holder).await?;
                if receiver.authority_changed(pinned.health_generation()) {
                    return Err(MonitoredJournalError::AuthorityLost);
                }
                with_client(client).await.map(Some)
            };
            tokio::select! {
                biased;
                () = async {
                    while !monitor.authority_changed(pinned.health_generation()) {
                        if monitor.changed().await.is_err() {
                            break;
                        }
                    }
                } => Err(MonitoredJournalError::AuthorityLost),
                result = connect_and_run => result,
            }
        };

        // Keep the watch and lease callback in this future so cancellation or
        // any startup failure also drops every outstanding subscription.
        tokio::select! {
            biased;
            () = shutdown.cancelled() => Ok(None),
            result = watch.run(shutdown.child_token()) => {
                result.map_err(MonitoredJournalError::InvalidationWatch)?;
                Err(MonitoredJournalError::AuthorityLost)
            }
            result = serve => result,
        }
    }
}

fn require_authenticated_monitor(nats: &NatsConfig) -> Result<(), MonitoredJournalError> {
    session_writer::require_authenticated(nats).map_err(|_| MonitoredJournalError::MonitorUnauthenticated)
}

fn require_authenticated_lease(nats: &NatsConfig) -> Result<(), MonitoredJournalError> {
    session_writer::require_authenticated(nats).map_err(|_| MonitoredJournalError::LeaseUnauthenticated)
}

/// Map the boot-pinned lease store onto the custody journal store explicitly.
/// Sibling journals and `SESSION_EVENTS` are never selected here.
fn journal_store(store: JournalLeaseStore) -> JournalStore {
    match store {
        JournalLeaseStore::PrimaryCompletions => JournalStore::PrimaryCompletions,
        JournalLeaseStore::SenderRecoveries => JournalStore::SenderRecoveries,
    }
}

fn series_from_config(config: &JournalLeaseClientConfig) -> Result<SeriesId, MonitoredJournalError> {
    format!("{}.{}", config.tenant(), config.store().as_str())
        .parse()
        .map_err(|_| MonitoredJournalError::Series)
}

async fn connect_lease(
    nats: &NatsConfig,
    config: JournalLeaseClientConfig,
    holder: JournalHolderWatermark,
) -> Result<MonitoredJournalLeaseClient, MonitoredJournalError> {
    require_authenticated_lease(nats)?;
    let series = series_from_config(&config)?;
    let prefix = config.inbox_prefix().map_err(|_| MonitoredJournalError::Inbox)?;
    let connection = connect_once_with_inbox_prefix(nats, nats.auth.clone(), NATS_TIMEOUT, &prefix)
        .await
        .map_err(|_| MonitoredJournalError::LeaseConnection)?;
    if holder.applied_revision(&series).is_none() {
        return Err(MonitoredJournalError::Watch);
    }
    let client = JournalLeaseClient::new(connection, SystemClock, config, holder);
    if client.series() != series {
        return Err(MonitoredJournalError::Series);
    }
    Ok(client)
}

async fn wait_until_ready(
    receiver: &mut JournalInvalidationReceiver,
) -> Result<JournalInvalidationReady, MonitoredJournalError> {
    loop {
        match receiver.require_ready() {
            Ok(ready) => return Ok(ready),
            Err(JournalInvalidationDenied::NotReady) => {
                receiver.changed().await?;
            }
            Err(error) => return Err(MonitoredJournalError::from(error)),
        }
    }
}
