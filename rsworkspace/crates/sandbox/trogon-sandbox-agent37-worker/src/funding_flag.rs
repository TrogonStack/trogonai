use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the Agent37 workspace wallet has refused this worker. It is shared by every clone of the API client,
/// so a refusal on any call is seen by the heartbeat and by new dispatches. Each transition is logged once.
#[derive(Debug, Default)]
pub struct FundingFlag(AtomicBool);

impl FundingFlag {
    pub fn is_unfunded(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn mark_unfunded(&self) {
        if !self.0.swap(true, Ordering::SeqCst) {
            tracing::warn!("the Agent37 wallet refused a request; this worker stops taking leases until it is funded");
        }
    }

    pub fn mark_funded(&self) {
        if self.0.swap(false, Ordering::SeqCst) {
            tracing::info!("the Agent37 wallet is funded again; this worker takes leases again");
        }
    }
}
