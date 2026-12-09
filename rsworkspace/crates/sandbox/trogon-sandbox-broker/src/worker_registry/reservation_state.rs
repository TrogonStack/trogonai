use std::collections::HashMap;
use std::time::SystemTime;

use trogon_sandbox_contract::{ProviderKind, WorkerId};

#[derive(Debug, Default)]
pub(super) struct ReservationState {
    pub(super) next_id: u64,
    pub(super) held: HashMap<u64, HeldReservation>,
}

/// One worker pick the worker's heartbeats may not count yet.
#[derive(Debug)]
pub(super) struct HeldReservation {
    pub(super) provider: ProviderKind,
    pub(super) worker: WorkerId,
    /// `None` while the dispatch is in flight. Its
    /// [`super::WorkerReservation`] frees it if the dispatch is dropped, so it
    /// does not age out.
    pub(super) settled: Option<SettledReservation>,
}

impl HeldReservation {
    /// Whether the pick still counts on top of a heartbeat emitted at
    /// `heartbeat_emitted_at`. `false` means the heartbeat counts the lease
    /// itself, so the caller removes the pick.
    pub(super) fn counts_on(&mut self, heartbeat_emitted_at: SystemTime) -> bool {
        let Some(settled) = self.settled.as_mut() else {
            return true;
        };
        match settled.watch {
            HeartbeatWatch::Seen(after) => heartbeat_emitted_at <= after,
            HeartbeatWatch::Baseline(Some(held)) if heartbeat_emitted_at <= held => true,
            // Heartbeats and dispatch replies travel separately, so the first
            // heartbeat newer than the one held at settle may have been emitted
            // before the worker launched the lease and arrived after its reply.
            // Only a heartbeat newer than that one surely counts the lease.
            HeartbeatWatch::Baseline(_) => {
                settled.watch = HeartbeatWatch::Seen(heartbeat_emitted_at);
                true
            }
        }
    }
}

/// A pick whose dispatch reached the worker, or may have.
#[derive(Debug)]
pub(super) struct SettledReservation {
    /// Broker clock. The hold ages out from here.
    pub(super) at: SystemTime,
    pub(super) watch: HeartbeatWatch,
}

/// Heartbeat times, all from the worker's clock, so clock skew between broker
/// and worker does not matter.
#[derive(Debug)]
pub(super) enum HeartbeatWatch {
    /// The `emitted_at` of the newest heartbeat the broker held at settle, if
    /// any. Neither it nor anything older counts the lease.
    Baseline(Option<SystemTime>),
    /// The first heartbeat seen after the baseline, which may still predate
    /// the lease. Any heartbeat after it counts the lease.
    Seen(SystemTime),
}
