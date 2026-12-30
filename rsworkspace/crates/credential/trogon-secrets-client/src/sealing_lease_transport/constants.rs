use std::time::Duration;

/// Encoded stream-lease request ceiling from the Files lease wire profile
/// (`docs/reference/files-sealing-leases.md`).
pub(crate) const MAX_REQUEST_BYTES: usize = 147_456;

/// Encoded `SealingLeaseReply` ceiling, including framing.
pub(crate) const MAX_REPLY_BYTES: usize = 147_460;

/// Decrypted stream-lease grant ceiling before decoding.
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

/// Stream stores that start sealing-required accept only cutover sequence zero
/// on these clients.
pub(crate) const REQUIRED_CUTOVER_SEQUENCE: u64 = 0;

pub(crate) const WIRE_DEPTH: usize = 32;
pub(crate) const WIRE_FIELDS: usize = 4_096;
