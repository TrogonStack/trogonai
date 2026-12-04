use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tokio::sync::MutexGuard as AsyncMutexGuard;
use trogon_sandbox_contract::{ProviderKind, WorkerId};

use super::reservation_state::{HeldReservation, ReservationState};
use super::reserved_load::ReservedLoad;
use super::worker_reservation::WorkerReservation;
use crate::core::lock::lock;

/// One pick in progress. Picks wait for each other, so the load it read stays
/// true until it reserves a worker or is dropped.
#[derive(Debug)]
pub struct PickScope<'a> {
    _gate: AsyncMutexGuard<'a, ()>,
    state: &'a Arc<Mutex<ReservationState>>,
    load: ReservedLoad,
}

impl<'a> PickScope<'a> {
    pub(super) fn new(
        gate: AsyncMutexGuard<'a, ()>,
        state: &'a Arc<Mutex<ReservationState>>,
        load: ReservedLoad,
    ) -> Self {
        Self {
            _gate: gate,
            state,
            load,
        }
    }

    pub fn load(&self) -> &ReservedLoad {
        &self.load
    }

    /// Counts `worker` as one lease busier until the reservation is settled
    /// and a later heartbeat includes it, or is dropped.
    pub fn reserve(self, provider: ProviderKind, worker: WorkerId) -> WorkerReservation {
        let mut state = lock(self.state);
        let id = state.next_id;
        state.next_id += 1;
        state.held.insert(
            id,
            HeldReservation {
                provider,
                worker,
                reserved_at: SystemTime::now(),
                counted_after: None,
            },
        );
        WorkerReservation::new(Arc::clone(self.state), id)
    }
}
