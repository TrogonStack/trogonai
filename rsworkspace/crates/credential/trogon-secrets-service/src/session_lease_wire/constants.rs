//! Size and lifetime bounds from the Session sealing lease wire contract.

/// Largest encoded `SessionLeaseRequest` accepted before decode.
pub const MAX_REQUEST_BYTES: usize = 147_456;
/// Largest encoded `SealingLeaseReply` the issuer may emit.
pub const MAX_REPLY_BYTES: usize = 147_460;
/// Largest encoded `SessionLeaseGrant` plaintext sealed into a reply.
pub const MAX_GRANT_BYTES: usize = 147_412;
/// Smallest authenticated xkv1 box the reply framing admits.
pub const MIN_XKEY_BOX_BYTES: usize = 45;
/// Largest authenticated xkv1 box the reply framing admits.
pub const MAX_XKEY_BOX_BYTES: usize = 147_456;
/// Maximum UTF-8 bytes in one wrap KEK reference.
pub const MAX_KEK_REF_BYTES: usize = 4_096;
/// Maximum opaque wrapped-share bytes on one wrap.
pub const MAX_WRAPPED_DEK_BYTES: usize = 65_536;
/// Minimum grant lifetime in whole seconds.
pub const MIN_LIFETIME_SECS: u64 = 54;
/// Maximum grant lifetime in whole seconds.
pub const MAX_LIFETIME_SECS: u64 = 60;
/// Session seal reservation is always one unit.
pub const SESSION_SEAL_UNITS: u32 = 1;
/// Sealed-at-creation cutover: sealing required from stream sequence zero.
pub const STREAM_CUTOVER_SEQUENCE: u64 = 0;
/// Canonical Session event store name on the trusted series.
pub const SESSION_EVENTS: &str = "SESSION_EVENTS";
/// xkv1 box framing prefix from NATS curve sealing.
pub const XKEY_BOX_PREFIX: &[u8] = b"xkv1";

pub(super) const MAX_WIRE_DEPTH: usize = 32;
pub(super) const MAX_WIRE_FIELDS: usize = 4_096;
