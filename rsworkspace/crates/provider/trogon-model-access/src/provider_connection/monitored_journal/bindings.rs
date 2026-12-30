//! Keep each protected journal inside the lifetime of its lease monitor.
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod pair;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use pair::{HandoffJournalConnections, HandoffJournals};

use std::sync::Arc;

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_nats::NatsConfig;
use trogon_secrets_client::{JournalLeaseClientConfig, JournalLeaseStore, TenantAccount};

use super::{MonitoredJournal, MonitoredJournalError};
use crate::provider_connection::validation::session::PrimaryCompletionJournal;
#[cfg(any(test, feature = "trusted-acp-peer"))]
use crate::provider_connection::validation::session::SenderRecoveryJournal;

/// The journal data connection and the two restricted lease connections
/// are independent. None of them can provision missing storage.
pub struct JournalConnections<'a> {
    pub storage: &'a Context,
    pub monitor: &'a NatsConfig,
    pub workload: &'a NatsConfig,
    pub lease: JournalLeaseClientConfig,
}

fn require_writer(
    config: &JournalLeaseClientConfig,
    tenant: &TenantAccount,
    store: JournalLeaseStore,
) -> Result<(), MonitoredJournalError> {
    if config.tenant() != tenant || config.store() != store || !config.permission().allows_seal() {
        return Err(MonitoredJournalError::Scope);
    }
    Ok(())
}

impl JournalConnections<'_> {
    /// Pass the journal into the turn host. Shutdown returns None and
    /// drops the operation, even while storage is opening.
    pub async fn with_primary<T, F: Future<Output = T>>(
        self,
        tenant: TenantAccount,
        shutdown: CancellationToken,
        run: impl FnOnce(Arc<PrimaryCompletionJournal>) -> F,
    ) -> Result<Option<T>, MonitoredJournalError> {
        require_writer(&self.lease, &tenant, JournalLeaseStore::PrimaryCompletions)?;
        MonitoredJournal::run_until_shutdown(
            self.monitor,
            self.workload,
            self.lease,
            shutdown,
            move |client| async move {
                let journal = PrimaryCompletionJournal::open(self.storage, tenant, Arc::new(client))
                    .await
                    .map_err(MonitoredJournalError::Storage)?;
                Ok(run(Arc::new(journal)).await)
            },
        )
        .await
    }

    /// Run the sender or reconnect under its own recovery watch. The
    /// operation must reconcile an uncertain delivery before any new send.
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    pub async fn with_sender_recovery<T, F: Future<Output = T>>(
        self,
        tenant: TenantAccount,
        shutdown: CancellationToken,
        run: impl FnOnce(SenderRecoveryJournal) -> F,
    ) -> Result<Option<T>, MonitoredJournalError> {
        require_writer(&self.lease, &tenant, JournalLeaseStore::SenderRecoveries)?;
        MonitoredJournal::run_until_shutdown(
            self.monitor,
            self.workload,
            self.lease,
            shutdown,
            move |client| async move {
                let journal = SenderRecoveryJournal::open(self.storage, tenant, Arc::new(client))
                    .await
                    .map_err(MonitoredJournalError::Storage)?;
                Ok(run(journal).await)
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests;
