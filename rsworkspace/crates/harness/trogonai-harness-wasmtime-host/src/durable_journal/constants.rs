//! Constants for the `durable_journal` module.

use std::time::Duration;

/// How often a guest waiting for its claim to be revoked has its session access and
/// deadline sampled. Neither touches the store.
pub(super) const CLAIM_SAMPLE: Duration = Duration::from_millis(20);
