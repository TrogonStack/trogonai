//! Putting a child to work, and taking the owner down.

use trogonai_harness_subagent::execution::recovery::StartResult;
use trogonai_harness_subagent::execution::services::StartError;
use trogonai_harness_types::SessionId;

use trogonai_harness_subagent::execution::notification::NotificationSchedules;

use super::{CompletionCache, ExternalBusySet, Owner, Slot};

impl Owner<'_> {
    /// Puts a child to work, or wakes the slot already running it.
    ///
    /// `retry_interrupted` says this run is picking up work an earlier run was
    /// interrupted in the middle of. A child that already has a slot keeps it
    /// and the flag is folded in rather than replacing what is there, so a
    /// caller asking for an ordinary run cannot clear another caller's retry.
    ///
    /// # Errors
    ///
    /// [`StartError::OwnerClosed`] when this owner has stopped admitting work.
    pub fn start(&mut self, child_id: &SessionId, retry_interrupted: bool) -> Result<StartResult, StartError> {
        if self.closed {
            return Err(StartError::OwnerClosed);
        }
        // Before the slot lookup, not after: waking an existing slot drops the
        // stale outcome too, which is what keeps one child from ever holding a
        // slot and a completion at the same time.
        self.drop_completion(child_id);
        if let Some(slot) = self.slots.iter_mut().find(|slot| slot.child_id == *child_id) {
            slot.retry_interrupted = slot.retry_interrupted || retry_interrupted;
            slot.wake_requested = true;
            slot.restart_failed = false;
            return Ok(StartResult::AlreadyRunning);
        }
        self.slots.push(Slot::new(child_id.clone(), retry_interrupted));
        // Being past the `closed` guard is observable and is pinned by test; being past the
        // `already_running` return at :1395 is not, because that arm is only reachable after a
        // `Started` that has already set the flag.
        self.started_any = true;
        Ok(StartResult::Started)
    }

    /// Stops admitting work, tells everyone waiting, and lets go of
    /// everything live.
    ///
    /// It broadcasts to a reaper condition and joins the reaper thread; there is no reaper. It
    /// asks each slot's active worker to cancel and then to shut down; the worker handle is the
    /// field `Slot` does not have yet. It detaches the approval registry's worker routes; this
    /// owner has no registry field. And it raises `shutdown` and `cancel` on every slot before
    /// draining them. Those two flags exist for the worker threads to read, and a cooperative
    /// owner has none: a slot's run borrows the slot, so no run can be in flight while this
    /// holds `&mut self`, and every slot is let go of below without anything having read either
    /// flag. Raising them here would be a write nothing can observe.
    ///
    /// [`ChildWaiters`](trogonai_harness_subagent::execution::waiter::ChildWaiters) holds each
    /// waiter weakly, so there is nothing to wait for and nothing that could be freed early.
    ///
    /// Closing comes first, so a waiter that wakes and asks finds an owner that already refuses
    /// work; letting go of the live state comes last.
    ///
    /// Cooperatively, `join`'s `thread.join()` becomes awaiting the child's run, and that run
    /// is `slotMain` around `runChild`, which is the driver another agent holds.
    pub fn shutdown(&mut self) {
        self.closed = true;
        self.child_waiters.signal(None);
        self.slots.clear();
        self.completions = CompletionCache::new();
        self.recovery_external_busy = ExternalBusySet::new();
        self.notification_schedules = NotificationSchedules::default();
    }
}

#[cfg(test)]
mod tests;
