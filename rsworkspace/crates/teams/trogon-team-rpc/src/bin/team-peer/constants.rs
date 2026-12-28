/// Upper bound for `run-role --wait-seconds`.
pub(super) const MAX_WAIT_SECONDS: u64 = 300;
pub(super) const MAX_OPAQUE_BYTES: usize = 128;
/// Upper bound for `send --require-capability` values on one private role target.
pub(super) const MAX_REQUIRED_CAPABILITIES: usize = 16;
