use std::sync::{Arc, Mutex};

use trogon_sandbox_contract::WorkerHeartbeat;

use super::reservation_state::ReservationState;
use crate::core::lock::lock;

/// Picks this broker made that workers' heartbeats may not count yet.
#[derive(Debug)]
pub struct ReservedLoad {
    state: Arc<Mutex<ReservationState>>,
}

impl ReservedLoad {
    pub(super) fn new(state: Arc<Mutex<ReservationState>>) -> Self {
        Self { state }
    }

    /// This broker's picks of `heartbeat`'s worker that the heartbeat may have
    /// been emitted too early to include. Each heartbeat seen moves a settled
    /// pick toward ending, and a pick the heartbeat proves counted is dropped.
    pub fn uncounted(&self, heartbeat: &WorkerHeartbeat) -> u64 {
        let mut uncounted = 0;
        lock(&self.state).held.retain(|_, held| {
            if held.provider != heartbeat.provider || held.worker != heartbeat.worker_id {
                return true;
            }
            let counts = held.counts_on(heartbeat.emitted_at);
            uncounted += u64::from(counts);
            counts
        });
        uncounted
    }
}
