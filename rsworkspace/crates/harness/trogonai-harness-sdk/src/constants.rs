//! Retention bounds the session facade enforces.

/// Most observed events one session retains.
pub(crate) const MAX_EVENTS: usize = 65_536;

/// Most observed bytes one session retains.
pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
