use super::DrainBudget;
use std::time::Duration;

/// How much of the body one channel message carries.
///
/// Small enough that a token appears as soon as the provider writes it, rather
/// than when enough of them accumulate to fill a page.
pub(super) const CHUNK_BYTES: usize = 8 * 1024;

/// How many chunks may sit unread before the reading thread waits.
///
/// A bound rather than an unbounded channel, so a caller that stops reading
/// stops the download instead of buffering the rest of the turn into memory.
pub(super) const CHUNK_BACKLOG: usize = 32;

pub(super) const POOL_DRAIN_BUDGET: DrainBudget = DrainBudget {
    time: Duration::from_secs(2),
    bytes: 64 * 1024,
};

pub(super) const MAX_ADMITTED_TLS_ROOTS: usize = 64;

pub(super) const MAX_ADMITTED_TLS_ROOT_BYTES: usize = 64 * 1024;

pub(super) const MAX_ADMITTED_TLS_ROOT_SET_BYTES: usize = 1024 * 1024;
