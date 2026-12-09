use anyhow::Result;
use board_domain::thread::{ThreadCommand, ThreadError, ThreadEvent, ThreadState};
use trogon_decider_nats::{JetStreamStoreError, StreamSubjectResolver};
use trogon_decider_runtime::{ExecutionResult, StreamPosition};

use crate::{Family, Store, connector_write::ConnectorWriteIds};

/// A Thread subject revision together with the state folded no earlier than that revision.
///
/// The revision is read before the state, so an append pinned to it can only succeed when nothing
/// reached the subject after the state was observed.
pub(crate) struct ObservedThread {
    pub(crate) position: Option<StreamPosition>,
    pub(crate) state: ThreadState,
}

pub(crate) fn is_revision_conflict(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<JetStreamStoreError<crate::ResolveError>>(),
            Some(JetStreamStoreError::OptimisticConcurrencyConflict(_))
        ) || matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::RevisionConflict))
    })
}

impl Store {
    pub(crate) async fn observe_thread(&self, board: &str, thread: &str) -> Result<ObservedThread> {
        let physical = self
            .aggregate(board, Family::Thread)?
            .0
            .subject_resolver()
            .resolve_subject_state(self.stream(), thread)
            .await?;
        let state = Box::pin(self.thread_state(board, thread)).await?;
        Ok(ObservedThread {
            position: physical.current_position,
            state,
        })
    }

    /// Appends through the shared decider runtime, guarded by the observed revision of the one
    /// Thread subject the command targets.
    pub(crate) async fn commit_thread(
        &self,
        board: &str,
        command: &ThreadCommand,
        seen: &ObservedThread,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        self.commit_thread_with_ids(board, command, seen, ConnectorWriteIds::default())
            .await
    }

    pub(crate) async fn commit_thread_with_ids(
        &self,
        board: &str,
        command: &ThreadCommand,
        seen: &ObservedThread,
        ids: ConnectorWriteIds,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        Box::pin(self.append_thread_recorded_with_ids(board, command, seen.position, Some(&command.actor), ids)).await
    }

    pub(crate) async fn commit_thread_at(
        &self,
        board: &str,
        command: &ThreadCommand,
        expected: Option<StreamPosition>,
        ids: ConnectorWriteIds,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        Box::pin(self.append_thread_recorded_with_ids(board, command, expected, Some(&command.actor), ids)).await
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
