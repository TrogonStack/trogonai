//! Module constants.

pub(super) const WRITER_LOCK_POISONED: &str = "shared writer lock poisoned by a panicking holder";

/// What `initialize` reports as the runtime's own version: `agentInfo.version`.
pub(super) const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
