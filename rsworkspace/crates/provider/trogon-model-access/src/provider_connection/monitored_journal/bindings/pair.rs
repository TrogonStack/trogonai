//! One cancellation boundary for the three journal holders of a fresh handoff.
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use trogon_secrets_client::{JournalLeaseStore, TenantAccount};

use super::{JournalConnections, MonitoredJournalError, require_writer};
use crate::provider_connection::validation::session::{PrimaryCompletionJournal, SenderRecoveryJournal};

/// The sender and recipient have independent completion grants. Only the
/// sender needs recovery access. A reconnect uses a single holder instead.
pub struct HandoffJournalConnections<'a> {
    pub sender: JournalConnections<'a>,
    pub recipient: JournalConnections<'a>,
    pub recovery: JournalConnections<'a>,
}

/// Install the two completion journals in the respective turn hosts and
/// borrow the recovery journal for the sender role inside the callback.
pub struct HandoffJournals {
    pub sender: Arc<PrimaryCompletionJournal>,
    pub recipient: Arc<PrimaryCompletionJournal>,
    pub recovery: SenderRecoveryJournal,
}

impl HandoffJournalConnections<'_> {
    /// Validate all scopes before any network I/O. Keep the watches in this
    /// future for the whole handoff. Cancellation produces no confirmation.
    pub async fn run<T, F: Future<Output = T>>(
        self,
        tenant: TenantAccount,
        shutdown: CancellationToken,
        run: impl FnOnce(HandoffJournals) -> F,
    ) -> Result<Option<T>, MonitoredJournalError> {
        for config in [&self.sender.lease, &self.recipient.lease] {
            require_writer(config, &tenant, JournalLeaseStore::PrimaryCompletions)?;
        }
        require_writer(&self.recovery.lease, &tenant, JournalLeaseStore::SenderRecoveries)?;
        if self.sender.lease.runtime_service() == self.recipient.lease.runtime_service()
            || self.recovery.lease.runtime_service() == self.recipient.lease.runtime_service()
        {
            return Err(MonitoredJournalError::Scope);
        }
        let sender = self
            .sender
            .with_primary(tenant.clone(), shutdown.clone(), move |sender| async move {
                let recipient = self
                    .recipient
                    .with_primary(tenant.clone(), shutdown.clone(), move |recipient| {
                        self.recovery.with_sender_recovery(tenant, shutdown, move |recovery| {
                            run(HandoffJournals {
                                sender,
                                recipient,
                                recovery,
                            })
                        })
                    })
                    .await?;
                recipient.unwrap_or(Ok(None))
            })
            .await?;
        sender.unwrap_or(Ok(None))
    }
}
