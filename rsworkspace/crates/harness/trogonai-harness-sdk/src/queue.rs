//! Identified durable intake, independent of session execution.

use std::sync::Arc;

use trogonai_harness_acp::worker_handoff::{InboxEnqueueError, WorkerInbox};
use trogonai_harness_agent::portable_journal::JournalError;
use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::journal::{JournalId, JournalStoreError};

use crate::{Error, SessionId, System};

pub use trogonai_harness_agent::portable_journal::{JournalInputId as QueuedInputId, JournalState as QueueSnapshot};

/// Typed refusal at an admitted durable inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QueueError {
    /// Input is invalid, including an identified retry with different content.
    #[error("durable queue input is invalid")]
    InvalidInput,
    /// The canonical record or journal cannot be interpreted losslessly.
    #[error("durable queue state is invalid")]
    InvalidState,
    /// The host capability names a different canonical identity.
    #[error("durable queue binding does not match the session")]
    BindingMismatch,
    /// The host cannot acknowledge this operation.
    #[error("durable queue storage is unavailable")]
    Unavailable,
}

/// Host-admitted store and exact canonical namespace, never a worker claim.
pub struct JournalCapability {
    session: SessionId,
    journal: JournalId,
    store: Arc<dyn HandoffStore>,
}

impl JournalCapability {
    pub(crate) fn into_parts(self) -> Result<(SessionId, JournalId, Arc<dyn HandoffStore>), QueueError> {
        if self.journal.as_str() != self.session.as_str() {
            return Err(QueueError::BindingMismatch);
        }
        Ok((self.session, self.journal, self.store))
    }

    /// Retains an explicit host binding without opening or claiming a worker.
    /// Intake requires the journal namespace to exactly match the session identity.
    pub fn admitted(session: SessionId, journal: JournalId, store: Arc<dyn HandoffStore>) -> Self {
        Self {
            session,
            journal,
            store,
        }
    }
}

/// Durable acknowledgement only; it contains no execution or terminal authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedReceipt {
    /// Exact canonical session selected by the host capability.
    pub session: SessionId,
    /// Exact input identity acknowledged by the existing journal.
    pub input: QueuedInputId,
}

/// Intake and observation handle whose drop never cancels a worker.
pub struct DurableIntake {
    session: SessionId,
    inbox: WorkerInbox,
}

impl DurableIntake {
    /// The canonical session this intake handle is admitted to address.
    pub fn session_id(&self) -> &SessionId {
        &self.session
    }

    /// Accepts an identified text follow-up before acknowledging it.
    /// Storage failures may follow persistence; retry the same identity and text.
    pub async fn enqueue(&self, id: QueuedInputId, text: &str) -> Result<QueuedReceipt, Error> {
        let input = self
            .inbox
            .enqueue_with_provenance(id, text, &[])
            .await
            .map_err(|error| match error {
                InboxEnqueueError::RetainedState(error) => journal_error(error),
                InboxEnqueueError::Input(error) | InboxEnqueueError::Append(error) => match error {
                    JournalError::Invalid | JournalError::TooLarge => QueueError::InvalidInput,
                    error => journal_error(error),
                },
            })?;
        Ok(QueuedReceipt {
            session: self.session.clone(),
            input,
        })
    }

    /// Replays acknowledged input and history without claiming or executing work.
    pub async fn reconnect(&self) -> Result<QueueSnapshot, Error> {
        self.inbox
            .reconnect()
            .await
            .map_err(|error| journal_error(error).into())
    }
}

impl System {
    /// Binds intake to an admitted canonical identity without creating a runtime.
    /// Only completed sessions with the currently selected default preferences are admitted.
    pub async fn intake(&self, id: &SessionId, capability: JournalCapability) -> Result<DurableIntake, Error> {
        if &capability.session != id || capability.journal.as_str() != id.as_str() {
            return Err(QueueError::BindingMismatch.into());
        }
        let canonical = crate::canonical::admit_intake(self, id).await?;
        let inbox = WorkerInbox::new(capability.store, capability.journal);
        let observed = inbox.reconnect().await.map_err(journal_error)?;
        if !observed.history().is_empty()
            && (observed.history() != canonical.history.turns()
                || observed.context_history_start() != canonical.history.context_start())
        {
            return Err(QueueError::BindingMismatch.into());
        }
        if observed.open_turn().is_some() {
            return Err(QueueError::InvalidState.into());
        }
        Ok(DurableIntake {
            session: id.clone(),
            inbox,
        })
    }
}

pub(crate) fn journal_error(error: JournalError) -> QueueError {
    match error {
        JournalError::UnsupportedVersion
        | JournalError::Order
        | JournalError::Invalid
        | JournalError::TooLarge
        | JournalError::UnresolvedToolCall(_)
        | JournalError::Store(
            JournalStoreError::Invalid | JournalStoreError::TooLarge | JournalStoreError::BlobsUnsupported,
        ) => QueueError::InvalidState,
        JournalError::Poisoned
        | JournalError::Unacknowledged
        | JournalError::Store(
            JournalStoreError::Fenced | JournalStoreError::ConflictingAppend | JournalStoreError::Unavailable,
        ) => QueueError::Unavailable,
    }
}
