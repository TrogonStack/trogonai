//! The pass an owner makes over its own finished slots.
//!
//! Two consequences worth naming, because both look like omissions.

use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::{Owner, SlotFinalizer};

/// What a reaping pass leaves for the next one.
///
/// A pass cannot sleep, so it says which of those the caller is standing in for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaperPause {
    /// The owner is closed and no later reaper pass can do work.
    Closed,
    /// Nothing is on a clock. Only a newly finished slot or a newly registered
    /// report gives the next pass anything to do, so there is no point coming
    /// back until one of those happens.
    UntilWoken,
    /// Nothing is ready yet and the earliest report comes due at this moment. A
    /// moment that has already passed means come straight back: the pass has
    /// already polled once for the reading it was given.
    UntilDue(UnixMillis),
}

impl Owner<'_> {
    /// Takes down every slot whose run has stopped, puts back to work the ones
    /// that asked for another pass, and turns any reporting clock that is due.
    ///
    /// Answers what to wait for before the next pass. Callers reach this
    /// between turns rather than inside one: it takes the owner, so it cannot
    /// run while a child's turn holds it.
    pub async fn reap(&mut self, now_ms: UnixMillis) -> ReaperPause {
        if self.closed {
            return ReaperPause::Closed;
        }

        while let Some(child_id) = self.next_reapable_child() {
            if self.should_restart_child(&child_id) {
                self.restart_joined_slot(&child_id);
                continue;
            }
            let Some(slot) = self.remove_slot(&child_id) else {
                // Unreachable: the slot was just selected out of the same
                // list. Stopping rather than going round again, because the
                // slot would still be selectable and the pass would not end.
                break;
            };
            self.cache_completion(slot.child_id, slot.result);
        }

        self.poll_notifications(now_ms).await;
        self.next_notification_check()
            .map_or(ReaperPause::UntilWoken, ReaperPause::UntilDue)
    }

    /// Answers whether there was a slot to re-arm.
    ///
    /// There is no thread here, so this re-arms the slot and stops.
    ///
    /// That is also why nothing here ever sets `restart_failed`. The field itself stays,
    /// because [`Owner::start`] still clears it (:1392) and the pass still reads it.
    ///
    /// `finalizer` is one: selection takes only [`SlotFinalizer::Unclaimed`] slots, and the
    /// `.reaper` claim that would have made the reset mean something is not written here.
    /// `restart_failed` is the other: a restart needs `wake_requested`, and selection passes
    /// over a slot that has both, so `restart_failed` is false by the time this runs. Writing
    /// either would be a value nothing can read.
    ///
    /// [`StartError::ThreadSpawnFailed`]: trogonai_harness_subagent::execution::services::StartError::ThreadSpawnFailed
    pub(super) fn restart_joined_slot(&mut self, child_id: &SessionId) -> bool {
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.child_id == *child_id) else {
            return false;
        };
        slot.mark_running();
        slot.cancel = false;
        slot.wake_requested = false;
        self.started_any = true;
        true
    }

    /// The child whose slot this pass may take next.
    fn next_reapable_child(&self) -> Option<SessionId> {
        self.slots
            .iter()
            .find(|slot| {
                slot.is_finished()
                    && slot.finalizer == SlotFinalizer::Unclaimed
                    && !(slot.wake_requested && slot.restart_failed)
            })
            .map(|slot| slot.child_id.clone())
    }

    /// Whether the named child's slot should go round again rather than be
    /// taken down.
    ///
    /// [`Owner::should_restart`] asks the same question of a slot in hand,
    /// which a caller holding the owner mutably cannot produce.
    pub(super) fn should_restart_child(&self, child_id: &SessionId) -> bool {
        self.find_slot(child_id).is_some_and(|slot| self.should_restart(slot))
    }
}

#[cfg(test)]
mod tests;
