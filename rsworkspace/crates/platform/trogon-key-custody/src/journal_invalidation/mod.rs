//! Provider-journal series watch and publication over `SEALING_KEY_INVALIDATIONS`.
//!
//! Each [`JournalInvalidationWatch`] and [`JournalInvalidationPublisher`] is boot-pinned
//! to exactly one [`JournalStore`]. Sibling journals, `SESSION_EVENTS`, and other stores
//! are refused. Catch-up, incarnation, replica floor and fail-closed publication reuse
//! the Session invalidation machinery privately without broadening Session constructors.

mod holder;
mod publisher;
mod watch;

#[cfg(test)]
mod tests;

pub use holder::JournalHolderWatermark;
pub use publisher::{JournalInvalidationPublisher, JournalInvalidationPublisherError};
pub use watch::{JournalInvalidationReceiver, JournalInvalidationWatch, JournalInvalidationWatchError};

pub use crate::session_invalidation::{
    SessionInvalidationDenied as JournalInvalidationDenied, SessionInvalidationHealth as JournalInvalidationHealth,
    SessionInvalidationReady as JournalInvalidationReady, SessionInvalidationUnhealthy as JournalInvalidationUnhealthy,
    SessionInvalidationWatchState as JournalInvalidationWatchState,
};
