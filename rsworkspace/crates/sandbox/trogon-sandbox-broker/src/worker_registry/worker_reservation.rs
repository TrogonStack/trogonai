use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use super::reservation_state::{HeartbeatWatch, ReservationState, SettledReservation};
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

    /// The dispatch reached the worker, or may have. `newest_heartbeat` is the
    /// `emitted_at` of the newest heartbeat the broker held for the worker when
    /// the dispatch ended, if any. The pick keeps counting until a picker sees
    /// a second heartbeat emitted after it, since the first may have been sent
    /// before the lease launched and arrived after the reply, or until the hold
    /// ages out from now.
    pub fn settle(mut self, newest_heartbeat: Option<SystemTime>) {
        self.settled = true;
        if let Some(held) = lock(&self.state).held.get_mut(&self.id) {
            held.settled = Some(SettledReservation {
                at: SystemTime::now(),
                watch: HeartbeatWatch::Baseline(newest_heartbeat),
            });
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
