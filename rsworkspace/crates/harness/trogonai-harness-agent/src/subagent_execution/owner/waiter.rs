//! What an owner does with the callers waiting on its children.
//!
//! `signalChildWaitersLocked` loses its suffix for the same reason the
//! notification methods did: the receiver now says what the suffix said.

use trogonai_harness_subagent::execution::waiter::ChildWaiter;
use trogonai_harness_types::SessionId;

use super::{Owner, OwnerClosedError};

impl Owner<'_> {
    /// Takes a waiter that wants to be told when its child's run ends.
    ///
    /// The waiter is held weakly, so a caller that drops it has thereby unregistered it and
    /// need not say so.
    ///
    /// # Errors
    ///
    /// [`OwnerClosedError`] when the owner has stopped taking work, since a waiter
    /// registered then would never be signalled.
    pub fn register_child_waiter(&mut self, waiter: &ChildWaiter) -> Result<(), OwnerClosedError> {
        if self.closed {
            return Err(OwnerClosedError);
        }
        self.child_waiters.register(waiter);
        Ok(())
    }

    /// Lets go of one waiter before it is dropped.
    pub fn unregister_child_waiter(&mut self, waiter: &ChildWaiter) {
        self.child_waiters.remove(waiter);
    }

    /// Tells one child's waiters, or every waiter, that the run they wait for
    /// has ended.
    pub fn signal_child_waiters(&mut self, child_id: Option<&SessionId>) {
        self.child_waiters.signal(child_id);
    }
}
