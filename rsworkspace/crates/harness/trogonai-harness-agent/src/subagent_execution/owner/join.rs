//! Collecting a child's run for the caller that asked for it.
//!
//! The `.reaper` arm at :1431 goes, because the state it waits on has no
//! writer. `slot.finalizer = .reaper` is written once, at :2449, to hold a
//! slot across the `mutex.unlock` on the next line while a worker thread is
//! joined; there is no mutex and no window, so it did not port, which the
//! mutation sweep on the reaper confirmed rather than assumed.
//!
//! The `while (true)` goes with it. The loop exists only to re-check after
//! that arm's wait, so with no arm to wait there is nothing to go round for,
//! and the port is straight-line.

use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::execution::recovery::{ChildResult, JoinError};
use trogonai_harness_types::SessionId;

use super::{Owner, ResumeAccess, SlotFinalizer};

/// What a caller found when it asked to collect a child's run.
///
/// Naming the two states keeps the claim and the settle separable, which is what lets the half
/// either side of the wait be tested without a driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum JoinClaim {
    /// The child had no slot and the cache held how its run ended, so there is
    /// nothing to wait for and this is the answer.
    Cached(ChildResult),
    /// The slot is now claimed for this caller. Its run has to be driven, and
    /// then settled with [`Owner::settle_join`].
    Claimed,
}

impl Owner<'_> {
    /// Drives the slots scheduled by a caller that will release this owner.
    ///
    /// Each child retains its durable execution outcome independently of the
    /// command receipt that queued it.
    pub(crate) async fn drive_started(&mut self, access: &ResumeAccess<'_>, host: &SessionHost<'_>) {
        let children: Vec<_> = self.slots.iter().map(|slot| slot.child_id.clone()).collect();
        for child in children {
            let result = self.join(&child, access, host).await;
            host.tracer.write_log(
                "subagent",
                format_args!("ordinary child yielded child_id={} outcome={result:?}", child.as_str()),
            );
        }
    }

    /// Claims a child's slot for the caller about to wait on it.
    ///
    /// # Errors
    ///
    /// [`JoinError::ChildNotActive`] when the child has neither a slot here
    /// nor a remembered outcome.
    ///
    /// [`JoinError::JoinInProgress`] when another caller has already claimed
    /// the slot. Whether production can reach that state at all is open until
    /// the run driver lands: a caller reaching an owner holds `&mut self` for
    /// the whole of its wait, so a second caller cannot be inside `join` at
    /// the same time. The guard is written and pinned rather than assumed away,
    /// because the question is settled by `slotMain`, which is not written yet.
    pub(super) fn claim_for_join(&mut self, child_id: &SessionId) -> Result<JoinClaim, JoinError> {
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.child_id == *child_id) else {
            return self
                .take_completion(child_id)
                .map(JoinClaim::Cached)
                .ok_or(JoinError::ChildNotActive);
        };
        if slot.finalizer == SlotFinalizer::Caller {
            return Err(JoinError::JoinInProgress);
        }
        slot.finalizer = SlotFinalizer::Caller;
        Ok(JoinClaim::Claimed)
    }

    /// Settles a slot whose run has ended, and hands back what it came to.
    ///
    /// This is `join` from the relock at :1441 to its return. A slot somebody
    /// asked to run again is put back to work and kept; any other is taken
    /// down. Either way the caller is told what the run that just ended came
    /// to, which is read before the slot is disturbed because putting it back
    /// to work leaves the old result standing.
    ///
    /// There is no reaper thread and no condition, so neither broadcast ports.
    ///
    /// Answers [`None`] for a child with no slot. It is reported rather than assumed away so
    /// that a caller which does reach it is told the child is not running instead of being
    /// handed an invented result.
    pub(super) fn settle_join(&mut self, child_id: &SessionId) -> Option<ChildResult> {
        let result = self.find_slot(child_id)?.result;
        if self.should_restart_child(child_id) {
            self.restart_joined_slot(child_id);
        } else {
            drop(self.remove_slot(child_id));
        }
        Some(result)
    }

    /// Waits for one child's current run to end, then hands back what it came
    /// to.
    ///
    /// The drive is `Owner::slot_main`, the only thing in this workspace that can move a
    /// child's run forward - see `run.rs`'s module doc.
    ///
    /// # Errors
    ///
    /// Whatever `Owner::claim_for_join` returns an error for.
    pub async fn join(
        &mut self,
        child_id: &SessionId,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
    ) -> Result<ChildResult, JoinError> {
        match self.claim_for_join(child_id)? {
            JoinClaim::Cached(result) => Ok(result),
            JoinClaim::Claimed => {
                self.slot_main(child_id, access, host).await;
                #[expect(
                    clippy::expect_used,
                    reason = "slot_main marks a claimed slot finished, it never removes it"
                )]
                let result = self
                    .settle_join(child_id)
                    .expect("slot_main marks a claimed slot finished, it never removes it");
                Ok(result)
            }
        }
    }
}

#[cfg(test)]
mod tests;
