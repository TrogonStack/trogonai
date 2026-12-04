use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use super::reservation_state::ReservationState;
use crate::core::lock::lock;

/// A worker this broker picked for a lease. Dropping it before
/// [`WorkerReservation::settle`] frees the worker at once: the dispatch never
/// reached it, or the worker refused it.
#[derive(Debug)]
pub struct WorkerReservation {
    state: Arc<Mutex<ReservationState>>,
    id: u64,
    settled: bool,
}

impl WorkerReservation {
    pub(super) fn new(state: Arc<Mutex<ReservationState>>, id: u64) -> Self {
        Self {
            state,
            id,
            settled: false,
        }
    }

    /// The dispatch reached the worker, or may have. The pick keeps counting
    /// until the worker emits a heartbeat after `newest_heartbeat`, the
    /// `emitted_at` of the newest one the broker held for it when the dispatch
    /// ended, or until the hold ages out. Both times come from the worker's
    /// clock, so clock skew between broker and worker does not matter.
    pub fn settle(mut self, newest_heartbeat: SystemTime) {
        self.settled = true;
        if let Some(held) = lock(&self.state).held.get_mut(&self.id) {
            held.counted_after = Some(newest_heartbeat);
        }
    }
}

impl Drop for WorkerReservation {
    fn drop(&mut self) {
        if !self.settled {
            lock(&self.state).held.remove(&self.id);
        }
    }
}
