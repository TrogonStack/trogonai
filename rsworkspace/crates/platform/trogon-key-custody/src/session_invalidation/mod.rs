//! Session series watch over the protected `SEALING_KEY_INVALIDATIONS` bucket.
//!
//! ADR 0083 Decision 7: one tenant `SESSION_EVENTS` series starts with
//! `watch_with_history`, fixes a catch-up boundary, resumes with
//! `watch_from_revision` under the same stream incarnation, and refuses work
//! while unhealthy. Global revision skips from unrelated series are not gaps;
//! the highest per-series invalidation drives monotone evictions.

mod constants;
mod holder;
mod profile;
mod state;
mod watch;

#[cfg(test)]
mod tests;

pub use constants::SEALING_KEY_INVALIDATIONS_BUCKET;
pub use holder::SessionHolderWatermark;
pub use state::{
    SessionInvalidationDenied, SessionInvalidationHealth, SessionInvalidationReady, SessionInvalidationUnhealthy,
    SessionInvalidationWatchState,
};
pub use watch::{SessionInvalidationReceiver, SessionInvalidationWatch, SessionInvalidationWatchError};

#[cfg(any(test, feature = "test-support"))]
pub use watch::ResumeProbe;
