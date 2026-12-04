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
    /// `hold` bounds how long a settled pick counts without a heartbeat that
    /// includes it, for a worker that stops heartbeating. It starts when the
    /// dispatch settles; a pick still in flight counts until it settles or is
    /// dropped.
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
        lock(&self.state).held.retain(|_, held| {
            held.settled
                .as_ref()
                .is_none_or(|settled| now.duration_since(settled.at).map_or(true, |age| age <= self.hold))
        });
        PickScope::new(gate, &self.state, ReservedLoad::new(Arc::clone(&self.state)))
    }
}
