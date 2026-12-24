//! Keeping a project's latest pointer in step with what was committed.
//!
//! There are two ways in. Starting a session moves the pointer once, around
//! the start, through [`StartLatestPointer`]. Anything else that has to move
//! the pointer once, such as repairing one that was never finished or taking a
//! recovered session out of it, publishes directly. No session moves it on its
//! later commits.

use crate::constants::RECOVERY_ATTEMPTS;
use std::sync::{Arc, OnceLock};

use trogonai_harness_host::{CancelToken, Clock, Timer};

use crate::durable_state::DurableSessionState;
use crate::latest_pointer::{
    CommitWait, ConditionalLatestReplacement, InitialIndexEffect, LatestCache, LatestCandidate, LatestError,
    read_latest_snapshot_token,
};
use crate::listing::latest_workspace_summary_except;
use crate::log::{CommitLifecycleError, CommitPreparation, SessionOpenError};
use crate::store::SessionStore;
use crate::writable::SessionHost;

/// What a wait for the commit boundary is spent on, held rather than borrowed.
///
/// The lifecycle outlives the call that made it, so what it waits on has to be something it
/// owns.
#[derive(Clone)]
pub struct HeldCommitWait {
    /// How long to keep asking for the boundary before giving up.
    pub within: std::time::Duration,
    /// Clock used to measure the wait.
    pub clock: Arc<dyn Clock>,
    /// What the wait sleeps on between asks.
    pub timer: Arc<dyn Timer>,
    /// What the caller gives up through.
    pub cancel: CancelToken,
}

impl HeldCommitWait {
    /// The same wait, for the length of one call.
    #[must_use]
    pub fn borrowed(&self) -> CommitWait<'_> {
        CommitWait {
            within: self.within,
            clock: self.clock.as_ref(),
            timer: self.timer.as_ref(),
            cancel: &self.cancel,
        }
    }

    /// The same wait, with a different deadline.
    #[must_use]
    pub fn within(&self, within: std::time::Duration) -> Self {
        Self { within, ..self.clone() }
    }
}

impl std::fmt::Debug for HeldCommitWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldCommitWait")
            .field("within", &self.within)
            .finish_non_exhaustive()
    }
}

/// The latest pointer, moved once around the start of a session.
///
/// It is readied before the session's directory exists and then either
/// published with the session that was started or aborted.
pub(crate) struct StartLatestPointer {
    cache: LatestCache,
    wait: HeldCommitWait,
    prior_latest: Option<Arc<OnceLock<Option<crate::latest_pointer::LatestPointer>>>>,
}

impl StartLatestPointer {
    pub(crate) fn observing_prior_latest(
        mut self,
        observation: Arc<OnceLock<Option<crate::latest_pointer::LatestPointer>>>,
    ) -> Self {
        self.prior_latest = Some(observation);
        self
    }
}

impl std::fmt::Debug for StartLatestPointer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartLatestPointer")
            .field("wait", &self.wait)
            .finish_non_exhaustive()
    }
}

impl StartLatestPointer {
    /// Marks the pointer pending for the session about to be started.
    ///
    /// # Errors
    ///
    /// [`CommitLifecycleError`] naming why the pointer could not be readied;
    /// the start does not happen then.
    pub(crate) async fn prepare(
        &mut self,
        commit: &CommitPreparation,
        cancel: &CancelToken,
    ) -> Result<(), CommitLifecycleError> {
        self.cache
            .begin(
                &commit.session_id,
                &commit.previous_workspace_root,
                &commit.next_workspace_root,
                CommitWait {
                    within: commit.commit_lock_deadline,
                    clock: self.wait.clock.as_ref(),
                    timer: self.wait.timer.as_ref(),
                    cancel,
                },
            )
            .await
            .map_err(name_of)?;
        if let Some(observation) = self.prior_latest.take() {
            let _ = observation.set(self.cache.prior_ready());
        }
        Ok(())
    }

    /// Points at the session that was started.
    ///
    /// # Errors
    ///
    /// [`CommitLifecycleError`] naming why the pointer was left pending.
    pub(crate) async fn publish(&mut self, state: &DurableSessionState) -> Result<(), CommitLifecycleError> {
        self.cache.publish(state).await.map_err(name_of)
    }

    /// Puts the pointer back, for a start that did not happen.
    pub(crate) fn abort(&mut self) {
        self.cache.abort();
    }
}

/// What a trace line calls a refusal from the pointer.
fn name_of(error: LatestError) -> CommitLifecycleError {
    CommitLifecycleError::new(match error {
        LatestError::BoundaryUnavailable => "CommitLockBusy",
        LatestError::BaselineChanged => "SessionLatestBaselineChanged",
        LatestError::PathUnsafe => "DurablePathUnsafe",
        LatestError::Invalid => "InvalidLatestPointer",
        LatestError::Cancelled => "SessionCommitCancelled",
        LatestError::Durable(_) | LatestError::Host(_) | LatestError::Index(_) => "LatestPointerUnwritable",
    })
}

/// The latest pointer of this store, to be moved around one start.
///
/// # Errors
///
/// [`SessionOpenError::NotFound`] when the store has no sessions directory to
/// write pointers into.
pub(crate) fn start_latest_pointer(
    store: &SessionStore,
    initial_index_effect: InitialIndexEffect,
    wait: HeldCommitWait,
) -> Result<StartLatestPointer, SessionOpenError> {
    let sessions = store.root().sessions().ok_or(SessionOpenError::NotFound)?.clone();
    Ok(StartLatestPointer {
        cache: LatestCache::new(sessions, initial_index_effect),
        wait,
        prior_latest: None,
    })
}

/// Writes the latest pointer for a session, outside of any commit.
///
/// # Errors
///
/// [`LatestError`], which says whether the boundary was held elsewhere, the
/// pointer changed since it was read, or the directory would not take it.
pub async fn publish_latest_pointer(
    store: &SessionStore,
    state: &DurableSessionState,
    effect: InitialIndexEffect,
    wait: &HeldCommitWait,
) -> Result<(), LatestError> {
    let sessions = store.root().sessions().ok_or(LatestError::BoundaryUnavailable)?.clone();
    let mut cache = LatestCache::new(sessions, effect);
    cache
        .begin(&state.id, &state.workspace_root, &state.workspace_root, wait.borrowed())
        .await?;
    cache.publish(state).await
}

/// Writes the latest pointer a previous run left unfinished.
///
/// # Errors
///
/// [`LatestError`], as for [`publish_latest_pointer`].
pub async fn repair_latest_pointer(
    store: &SessionStore,
    state: &DurableSessionState,
    wait: &HeldCommitWait,
) -> Result<(), LatestError> {
    publish_latest_pointer(store, state, InitialIndexEffect::Maintain, wait).await
}

/// Takes a recovered session out of its project's latest pointer.
///
/// The session that was recovered is no longer the one to go back to, so the
/// pointer has to name whichever session now is, and that has to be worked out
/// from what is on disk rather than assumed. Between working it out and writing
/// it another run may have moved the pointer, which is why what was read is
/// recorded first and the whole round is done again when it no longer holds.
///
/// # Errors
///
/// [`LatestError::BaselineChanged`] when every round lost that race, and
/// otherwise as for [`publish_latest_pointer`].
pub async fn publish_recovered_latest_pointer(
    store: &SessionStore,
    state: &DurableSessionState,
    recovered_id: &trogonai_harness_types::SessionId,
    wait: &HeldCommitWait,
    host: &SessionHost<'_>,
) -> Result<(), LatestError> {
    let sessions = store.root().sessions().ok_or(LatestError::BoundaryUnavailable)?.clone();
    for _ in 0..RECOVERY_ATTEMPTS {
        let observed_snapshot = read_latest_snapshot_token(&sessions, &state.workspace_root).await?;
        let discovered_latest = successor(store, state, host).await;
        let effect = InitialIndexEffect::ReplaceLatestIfCurrent(ConditionalLatestReplacement {
            expected_current_id: recovered_id.clone(),
            discovered_latest,
            observed_snapshot,
        });
        match publish_latest_pointer(store, state, effect, wait).await {
            Err(LatestError::BaselineChanged) => {}
            outcome => return outcome,
        }
    }
    Err(LatestError::BaselineChanged)
}

/// Whichever session a project would be resumed into next if not for the copy.
///
/// The copy is left out because a scan dates a session by when its log was last
/// written. A copy made a moment ago would be found first every time and hide
/// the session somebody really did leave off in.
async fn successor(
    store: &SessionStore,
    copy: &DurableSessionState,
    host: &SessionHost<'_>,
) -> Option<LatestCandidate> {
    latest_workspace_summary_except(store, &copy.workspace_root, &copy.id, host)
        .await
        .map(|summary| LatestCandidate {
            session_id: summary.id,
            updated_at: summary.updated_at_ms,
        })
}

#[cfg(test)]
#[path = "latest_publish_tests.rs"]
mod tests;
