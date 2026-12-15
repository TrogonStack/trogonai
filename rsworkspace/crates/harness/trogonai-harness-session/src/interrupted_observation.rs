//! Bounded observation for startup guidance, without taking resume authority.

use crate::constants::MAX_OBSERVATION_BYTES;
use std::time::Duration;

use trogonai_harness_host::{LockError, PrivateStore};
use trogonai_harness_types::SessionId;

use crate::conversation_storage::observe_conversation_recovery;
use crate::durable_state::{RecoveryCheckpoint, RecoveryCheckpointDisposition};
use crate::layout::WorkspaceRoot;
use crate::log::{Options, session_lock_name};
use crate::replay::replay_boundary;
use crate::store::SessionStore;
use crate::writable::SessionHost;

/// What a read-only startup observation established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptedObservation {
    /// A continuable checkpoint remains in an idle session.
    Interrupted,
    /// The session has no eligible checkpoint for this workspace.
    Ineligible,
    /// A writer currently owns the session.
    Busy,
    /// The state could not be established within the observation contract.
    Unavailable,
}

impl SessionStore {
    /// Observes a bounded current-format checkpoint without recovering or adopting it.
    ///
    /// Conversation sessions are read from their metadata and recovery
    /// checkpoint; event-log sessions are replayed. Unsupported formats,
    /// missing locks and oversized logs are unavailable;
    /// explicit resume retains its independent admission and reading policy.
    pub async fn observe_interrupted_session(
        &self,
        session_id: &SessionId,
        host: &SessionHost<'_>,
    ) -> InterruptedObservation {
        let Ok(dir) = self.open_session_dir(session_id).await else {
            return InterruptedObservation::Unavailable;
        };
        let store = PrivateStore::new(dir);
        let _writer = match store
            .lock_existing(
                &session_lock_name(),
                Duration::ZERO,
                host.clock.as_ref(),
                host.timer,
                host.cancel,
            )
            .await
        {
            Ok(Some(lock)) => lock,
            Err(LockError::Busy) => return InterruptedObservation::Busy,
            Ok(None) | Err(_) => return InterruptedObservation::Unavailable,
        };
        match observe_conversation_recovery(&store, MAX_OBSERVATION_BYTES).await {
            Ok(Some((metadata, checkpoint))) => {
                return self.classify(
                    session_id,
                    &metadata.id,
                    &metadata.workspace_root,
                    metadata.subagent_child,
                    checkpoint.as_ref(),
                );
            }
            Ok(None) => {}
            Err(_) => return InterruptedObservation::Unavailable,
        }
        let options = Options {
            commit_lock_deadline: Duration::ZERO,
            resolve_authority_intent: false,
            ..Options::default()
        };
        let Ok(boundary) = self
            .root()
            .capture_read_boundary_bounded(
                session_id,
                &options,
                host.clock.as_ref(),
                host.timer,
                host.cancel,
                MAX_OBSERVATION_BYTES,
            )
            .await
        else {
            return InterruptedObservation::Unavailable;
        };
        let Ok(state) = replay_boundary(boundary.log(), boundary.position()) else {
            return InterruptedObservation::Unavailable;
        };
        self.classify(
            session_id,
            &state.id,
            &state.workspace_root,
            state.subagent_child,
            state.recovery_checkpoint.as_ref(),
        )
    }

    fn classify(
        &self,
        session_id: &SessionId,
        recorded_id: &SessionId,
        workspace_root: &WorkspaceRoot,
        subagent_child: bool,
        checkpoint: Option<&RecoveryCheckpoint>,
    ) -> InterruptedObservation {
        if recorded_id != session_id || workspace_root != self.workspace_root() || subagent_child {
            return InterruptedObservation::Ineligible;
        }
        if checkpoint.is_some_and(|checkpoint| checkpoint.disposition == RecoveryCheckpointDisposition::Continuable) {
            InterruptedObservation::Interrupted
        } else {
            InterruptedObservation::Ineligible
        }
    }
}

#[cfg(test)]
#[path = "interrupted_observation_tests.rs"]
mod tests;
