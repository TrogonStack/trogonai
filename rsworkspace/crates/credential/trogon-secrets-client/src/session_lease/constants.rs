use std::time::Duration;

/// Literal store token in both the lease subject and the series id.
pub const SESSION_EVENTS_STORE: &str = "SESSION_EVENTS";

/// Nonempty literal suffix under the caller-scoped `_INBOX.` prefix the
/// Session lease server requires.
pub const SESSION_LEASE_INBOX_SUFFIX: &str = "session-lease";

/// Encoded `SessionLeaseRequest` ceiling from the Files lease wire profile
/// reused for Session (`docs/reference/files-sealing-leases.md`).
pub(crate) const MAX_REQUEST_BYTES: usize = 147_456;

/// Encoded `SealingLeaseReply` ceiling, including framing.
pub(crate) const MAX_REPLY_BYTES: usize = 147_460;

/// Decrypted `SessionLeaseGrant` ceiling before decoding.
pub(crate) const MAX_GRANT_BYTES: usize = 147_412;

/// Minimum authenticated xkv1 box length, including framing.
pub(crate) const MIN_XKEY_BOX_BYTES: usize = 45;

/// Maximum authenticated xkv1 box length, including framing.
pub(crate) const MAX_XKEY_BOX_BYTES: usize = 147_456;

/// Native NATS curve box prefix.
pub(crate) const XKV1_PREFIX: &[u8] = b"xkv1";

/// Shortest accepted grant lifetime (ADR#0083 Decision 7).
pub(crate) const MIN_LIFETIME: Duration = Duration::from_secs(54);

/// Longest accepted grant lifetime (ADR#0083 Decision 7).
pub(crate) const MAX_LIFETIME: Duration = Duration::from_secs(60);

/// SESSION_EVENTS starts sealing-required; only cutover sequence zero is
/// accepted on this client.
pub(crate) const REQUIRED_CUTOVER_SEQUENCE: u64 = 0;

/// How long a Session lease call waits when the caller sets nothing.
pub const DEFAULT_SESSION_LEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest a Session lease call may wait. A longer wait is refused rather
/// than clamped.
pub const MAX_SESSION_LEASE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) const WIRE_DEPTH: usize = 32;
pub(crate) const WIRE_FIELDS: usize = 4_096;
