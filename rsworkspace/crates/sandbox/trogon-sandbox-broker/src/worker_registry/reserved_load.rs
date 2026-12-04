use trogon_sandbox_contract::WorkerHeartbeat;

use super::reservation_state::HeldReservation;

/// Picks this broker made that workers' heartbeats may not count yet.
#[derive(Debug, Default, Clone)]
pub struct ReservedLoad {
    held: Vec<HeldReservation>,
}

impl ReservedLoad {
    pub(super) fn new(held: Vec<HeldReservation>) -> Self {
        Self { held }
    }

    /// This broker's picks of `heartbeat`'s worker that the heartbeat was
    /// emitted too early to include.
    pub fn uncounted(&self, heartbeat: &WorkerHeartbeat) -> u64 {
        self.held
            .iter()
            .filter(|held| {
                held.provider == heartbeat.provider
                    && held.worker == heartbeat.worker_id
                    && held.counted_after.is_none_or(|after| heartbeat.emitted_at <= after)
            })
            .count() as u64
    }
}
