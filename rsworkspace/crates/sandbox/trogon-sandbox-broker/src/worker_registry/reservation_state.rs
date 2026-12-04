use std::collections::HashMap;
use std::time::SystemTime;

use trogon_sandbox_contract::{ProviderKind, WorkerId};

#[derive(Debug, Default)]
pub(super) struct ReservationState {
    pub(super) next_id: u64,
    pub(super) held: HashMap<u64, HeldReservation>,
}

/// One worker pick the worker's heartbeats may not count yet.
#[derive(Debug, Clone)]
pub(super) struct HeldReservation {
    pub(super) provider: ProviderKind,
    pub(super) worker: WorkerId,
    /// The hold ages out from here.
    pub(super) reserved_at: SystemTime,
    /// `None` while the dispatch is in flight. Once the worker answered, the
    /// `emitted_at` of the newest heartbeat the broker held for it then: a
    /// heartbeat emitted later counts the lease itself.
    pub(super) counted_after: Option<SystemTime>,
}
