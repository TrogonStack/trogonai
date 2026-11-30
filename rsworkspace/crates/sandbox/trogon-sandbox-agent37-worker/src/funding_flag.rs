use std::sync::atomic::{AtomicU64, Ordering};

use crate::FundingGeneration;
use crate::constants::UNFUNDED;

/// Whether the Agent37 workspace wallet has refused this worker. It is shared by every clone of the API client,
/// so a refusal on any call is seen by the heartbeat and by new dispatches. Each transition is logged once.
///
/// The low bit is the unfunded flag and the rest counts refusals, so a clear that was decided before a newer
/// refusal landed cannot undo it.
#[derive(Debug, Default)]
pub struct FundingFlag(AtomicU64);

impl FundingFlag {
    pub fn is_unfunded(&self) -> bool {
        self.0.load(Ordering::SeqCst) & UNFUNDED != 0
    }

    /// The refusal count to hand back to [`Self::mark_funded_since`]; read it before the call that may clear the flag.
    pub fn generation(&self) -> FundingGeneration {
        FundingGeneration(self.0.load(Ordering::SeqCst) >> 1)
    }

    pub fn mark_unfunded(&self) {
        let previous = self
            .0
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                Some(((state >> 1) + 1) << 1 | UNFUNDED)
            })
            .unwrap_or_default();
        if previous & UNFUNDED == 0 {
            tracing::warn!("the Agent37 wallet refused a request; this worker stops taking leases until it is funded");
        }
    }

    /// Clears the flag unless a refusal arrived after `since` was read.
    pub fn mark_funded_since(&self, since: FundingGeneration) {
        let unfunded = (since.0 << 1) | UNFUNDED;
        if self
            .0
            .compare_exchange(unfunded, since.0 << 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            tracing::info!("the Agent37 wallet is funded again; this worker takes leases again");
        }
    }
}
