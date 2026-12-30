use std::time::Duration;

pub(crate) use crate::sealing_lease_transport::{
    MAX_GRANT_BYTES, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, REQUIRED_CUTOVER_SEQUENCE, WIRE_DEPTH, WIRE_FIELDS,
};

/// Literal store token in both the lease subject and the series id.
pub const SESSION_EVENTS_STORE: &str = "SESSION_EVENTS";

/// Nonempty literal suffix under the caller-scoped `_INBOX.` prefix the
/// Session lease server requires.
pub const SESSION_LEASE_INBOX_SUFFIX: &str = "session-lease";

/// How long a Session lease call waits when the caller sets nothing.
pub const DEFAULT_SESSION_LEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest a Session lease call may wait. A longer wait is refused rather
/// than clamped.
pub const MAX_SESSION_LEASE_TIMEOUT: Duration = Duration::from_secs(5);
