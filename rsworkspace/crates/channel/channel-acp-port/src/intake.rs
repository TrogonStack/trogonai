//! How far admitting has got through what was received. Messages are admitted
//! in the order they were received, so two counts say whether one already
//! received has yet to reach its lane.

use std::cell::Cell;

use tokio::sync::watch;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct Intake {
    received: Cell<u64>,
    admitted: watch::Sender<u64>,
}

impl Intake {
    pub(crate) fn received(&self) {
        self.received.set(self.received.get() + 1);
    }

    /// The earliest message still being admitted is done with: in its lane, or
    /// settled without reaching one.
    pub(crate) fn admitted(&self) {
        self.admitted.send_modify(|admitted| *admitted += 1);
    }

    /// Wait until every message received by now has been admitted. One received
    /// meanwhile is not waited for, so steady traffic cannot hold this up.
    pub(crate) async fn caught_up(&self) {
        let received = self.received.get();
        // Fails only once the sender is gone, and `self` holds it.
        let _ = self
            .admitted
            .subscribe()
            .wait_for(|admitted| *admitted >= received)
            .await;
    }
}
