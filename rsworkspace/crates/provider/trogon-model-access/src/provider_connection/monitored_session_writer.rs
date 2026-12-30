//! Production composition that connects a [`ManagedSessionWriter`] under a live
//! Session invalidation watch.
//!
//! Mirrors the dedicated Session lease issuer startup shape: open the protected
//! watch on a dedicated authenticated monitor connection, wait for catch-up,
//! bind the holder, connect the writer with the boot-pinned lease config, keep
//! the watch running for the writer's lifetime, and fail closed on watch loss.
//! Cancellation during any startup await returns `Ok(())` without detaching
//! work or invoking the writer callback.

use std::future::Future;

use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::session_invalidation::{
    SessionHolderWatermark, SessionInvalidationDenied, SessionInvalidationReady, SessionInvalidationReceiver,
    SessionInvalidationWatch, SessionInvalidationWatchError,
};
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_sealing::SeriesId;
use trogon_secrets_client::{SESSION_EVENTS_STORE, SessionLeaseClientConfig};
use trogon_session_plan::{ManagedPlanSourceLease, PlanOwners};

use super::constants::NATS_TIMEOUT;
use super::session_rpc::{ManagedAssignment, SessionStorage};
use super::session_writer::{ManagedSessionWriter, ManagedSessionWriterError};

#[cfg(any(test, feature = "trusted-acp-peer"))]
mod preissued;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use preissued::{HandoffRole, MonitoredHandoff, MonitoredOwnedHandoff, OwnedHandoffRole};

#[cfg(any(test, feature = "trusted-acp-peer"))]
mod deployment;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use deployment::{HandoffWorkerDeployment, open_handoff_workers};
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod journaled_pair;
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod preissued_prepare;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use journaled_pair::{JournaledHandoffWorker, ManagedHandoffHost, run_journaled_registry_handoff_pair};
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use preissued_prepare::{ManagedHandoffWorker, RegistryHandoffError, run_registry_handoff_pair};

/// Why a monitored Session writer refused to start or stopped serving.
#[derive(Debug, thiserror::Error)]
pub enum MonitoredSessionWriterError {
    #[error("Session writer monitor requires authenticated TLS")]
    MonitorUnauthenticated,
    #[error("managed Session worker could not attach")]
    Attach,
    #[error("managed Session RPC worker could not serve")]
    Serve,
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    #[error("managed Session handoff failed")]
    Handoff(#[source] super::session_rpc::PreissuedSessionReviewError),
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    #[error("managed Session handoff pair was refused")]
    Pair,
    #[error("Session writer monitor could not connect")]
    MonitorConnection,
    #[error("Session invalidation monitor did not catch up before the startup deadline")]
    CatchUpTimeout,
    #[error("Session writer series does not match the lease tenant")]
    Series,
    #[error("Session invalidation watch could not start or stopped")]
    InvalidationWatch(#[source] SessionInvalidationWatchError),
    #[error("Session invalidation authority was lost")]
    AuthorityLost,
    #[error(transparent)]
    InvalidationDenied(#[from] SessionInvalidationDenied),
    #[error(transparent)]
    Writer(#[from] ManagedSessionWriterError),
}

/// Drive a managed Session writer under a live Session invalidation watch.
pub struct MonitoredSessionWriter;

impl MonitoredSessionWriter {
    /// Serve one managed Session using the execution owner's storage, measured
    /// guest and independent launch and access pins. Each broker configuration
    /// must use a dedicated identity with only its own role's permissions.
    pub async fn run_worker<O>(
        monitor_nats: &NatsConfig,
        writer_nats: &NatsConfig,
        rpc_nats: &NatsConfig,
        config: SessionLeaseClientConfig,
        storage: SessionStorage,
        assignment: ManagedAssignment<O>,
        shutdown: CancellationToken,
    ) -> Result<(), MonitoredSessionWriterError>
    where
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    {
        let stop = shutdown.child_token();
        Self::run(monitor_nats, writer_nats, config, shutdown, move |writer| async move {
            let worker = storage
                .attach_managed_worker(assignment, &writer)
                .await
                .map_err(|_| MonitoredSessionWriterError::Attach)?;
            worker
                .run(rpc_nats, stop.cancelled())
                .await
                .map_err(|_| MonitoredSessionWriterError::Serve)
        })
        .await
    }

    /// Opens the invalidation watch on `monitor_nats`, waits for catch-up, connects
    /// a [`ManagedSessionWriter`] with the boot-pinned `config` and live holder,
    /// then keeps the watch alive until `with_writer` finishes, the watch fails
    /// closed, or `shutdown` cancels.
    ///
    /// `monitor_nats` must be a dedicated authenticated TLS monitor identity.
    /// `writer_nats` is the dedicated writer workload identity; writer TLS, seal
    /// permission, and inbox checks stay with [`ManagedSessionWriter::connect`].
    /// Cancellation during any startup await returns `Ok(())` without calling
    /// `with_writer`.
    pub async fn run<F, Fut>(
        monitor_nats: &NatsConfig,
        writer_nats: &NatsConfig,
        config: SessionLeaseClientConfig,
        shutdown: CancellationToken,
        with_writer: F,
    ) -> Result<(), MonitoredSessionWriterError>
    where
        F: FnOnce(ManagedSessionWriter<SessionHolderWatermark>) -> Fut,
        Fut: Future<Output = Result<(), MonitoredSessionWriterError>>,
    {
        Self::run_until_shutdown(monitor_nats, writer_nats, config, shutdown, with_writer)
            .await
            .map(|_| ())
    }

    // Keep cancellation distinct from a delivered result for one-shot callers.
    async fn run_until_shutdown<F, Fut, T>(
        monitor_nats: &NatsConfig,
        writer_nats: &NatsConfig,
        config: SessionLeaseClientConfig,
        shutdown: CancellationToken,
        with_writer: F,
    ) -> Result<Option<T>, MonitoredSessionWriterError>
    where
        F: FnOnce(ManagedSessionWriter<SessionHolderWatermark>) -> Fut,
        Fut: Future<Output = Result<T, MonitoredSessionWriterError>>,
    {
        require_authenticated_monitor(monitor_nats)?;
        let series = series_from_config(&config)?;
        let prefix =
            DottedNatsToken::new("_INBOX.monitor").map_err(|_| MonitoredSessionWriterError::MonitorConnection)?;

        let monitor_client = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(None),
            result = connect_once_with_inbox_prefix(monitor_nats, monitor_nats.auth.clone(), NATS_TIMEOUT, &prefix) => {
                result.map_err(|_| MonitoredSessionWriterError::MonitorConnection)?
            }
        };

        let watch = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(None),
            result = SessionInvalidationWatch::bind(jetstream::new(monitor_client), series) => {
                result.map_err(MonitoredSessionWriterError::InvalidationWatch)?
            }
        };

        let mut receiver = watch.subscribe();
        let serve = async {
            let pinned = tokio::time::timeout(NATS_TIMEOUT, wait_until_ready(&mut receiver))
                .await
                .map_err(|_| MonitoredSessionWriterError::CatchUpTimeout)??;
            let mut monitor = receiver.clone();
            let connect_and_run = async {
                let holder = receiver.holder()?;
                if receiver.authority_changed(pinned.health_generation()) {
                    return Err(MonitoredSessionWriterError::AuthorityLost);
                }
                let writer = ManagedSessionWriter::connect(writer_nats, config, holder).await?;
                if receiver.authority_changed(pinned.health_generation()) {
                    return Err(MonitoredSessionWriterError::AuthorityLost);
                }
                with_writer(writer).await.map(Some)
            };
            tokio::select! {
                biased;
                () = async {
                    while !monitor.authority_changed(pinned.health_generation()) {
                        if monitor.changed().await.is_err() {
                            break;
                        }
                    }
                } => Err(MonitoredSessionWriterError::AuthorityLost),
                result = connect_and_run => result,
            }
        };

        // Keep the watch and writer callback in this future so cancellation or
        // any startup failure also drops every outstanding subscription.
        tokio::select! {
            biased;
            () = shutdown.cancelled() => Ok(None),
            result = watch.run(shutdown.child_token()) => {
                result.map_err(MonitoredSessionWriterError::InvalidationWatch)?;
                Err(MonitoredSessionWriterError::AuthorityLost)
            }
            result = serve => result,
        }
    }
}

fn require_authenticated_monitor(nats: &NatsConfig) -> Result<(), MonitoredSessionWriterError> {
    super::session_writer::require_authenticated(nats).map_err(|_| MonitoredSessionWriterError::MonitorUnauthenticated)
}

fn series_from_config(config: &SessionLeaseClientConfig) -> Result<SeriesId, MonitoredSessionWriterError> {
    format!("{}.{}", config.tenant(), SESSION_EVENTS_STORE)
        .parse()
        .map_err(|_| MonitoredSessionWriterError::Series)
}

async fn wait_until_ready(
    receiver: &mut SessionInvalidationReceiver,
) -> Result<SessionInvalidationReady, MonitoredSessionWriterError> {
    loop {
        match receiver.require_ready() {
            Ok(ready) => return Ok(ready),
            Err(SessionInvalidationDenied::NotReady) => {
                receiver.changed().await?;
            }
            Err(error) => return Err(MonitoredSessionWriterError::from(error)),
        }
    }
}

#[cfg(test)]
mod tests;
