//! Shared hierarchy owner configuration values.

/// Value written for a live Project or Agent placement key.
pub(super) const LIVE: &[u8] = b"live";

/// Bounded page size for hierarchy feed catch-up replay.
pub(super) const PAGE_SIZE: u64 = 128;

/// Compare-and-set checkpoint conflict retries before failing closed.
pub(super) const CONFLICT_RETRIES: u32 = 3;
