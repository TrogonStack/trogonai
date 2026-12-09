use std::time::Duration;

/// How long a request is held for its verdict unless configured otherwise.
pub const DEFAULT_HOLD_TIMEOUT: Duration = Duration::from_secs(60);

/// The longest a request may be held. An upstream connection that is already
/// open may give up on an idle client well before this.
pub const MAX_HOLD_TIMEOUT: Duration = Duration::from_secs(600);

/// How many requests one lease's proxy holds at once unless configured otherwise.
pub const DEFAULT_MAX_HELD: usize = 8;

/// How many body bytes the held requests together keep in memory unless
/// configured otherwise.
pub const DEFAULT_MAX_HELD_BYTES: usize = 8 << 20;

/// Random bytes in a hold id, written as hex.
pub(super) const HOLD_ID_BYTES: usize = 16;

pub(super) const MALFORMED_VERDICT_REASON: &str = "request decider: a malformed held verdict";
