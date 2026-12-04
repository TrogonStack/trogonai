use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::sync::Mutex as AsyncMutex;

use super::pick_scope::PickScope;
use super::reservation_state::ReservationState;
use super::reserved_load::ReservedLoad;
use crate::core::lock::lock;

/// Workers this broker picked whose heartbeats may not count the lease yet.
///
/// A worker reports its load only in heartbeats, so a burst of picks inside
/// one heartbeat interval would all see the same load and land on the same
/// worker. Picks run one at a time through [`WorkerReservations::begin_pick`],
/// and each counts toward its worker until a later heartbeat includes it.
/// The map is per broker process: replicas do not see each other's picks.
#[derive(Debug)]
pub struct WorkerReservations {
    gate: AsyncMutex<()>,
    state: Arc<Mutex<ReservationState>>,
    hold: Duration,
}

impl WorkerReservations {
    /// `hold` bounds how long a pick counts without a heartbeat that includes
    /// it, for a worker that never answers or stops heartbeating.
    pub fn new(hold: Duration) -> Self {
        Self {
            gate: AsyncMutex::new(()),
            state: Arc::new(Mutex::new(ReservationState::default())),
            hold,
        }
    }

    pub async fn begin_pick(&self) -> PickScope<'_> {
        let gate = self.gate.lock().await;
        let now = SystemTime::now();
        let load = {
            let mut state = lock(&self.state);
            state.held.retain(|_, held| {
                now.duration_since(held.reserved_at)
                    .map_or(true, |age| age <= self.hold)
            });
            ReservedLoad::new(state.held.values().cloned().collect())
        };
        PickScope::new(gate, &self.state, load)
    }
}
