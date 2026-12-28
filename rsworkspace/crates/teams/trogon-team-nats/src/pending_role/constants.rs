use std::num::NonZeroU64;
use uuid::Uuid;

/// Bounded pending-role history replay ceiling (plus one for a concurrent append).
pub(super) const LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(4095);

/// Concurrent history reads during sender delegation admission.
pub(super) const DELEGATION_SCAN_CONCURRENCY: usize = 8;

/// Maximum lifetime of a pending request after creation.
pub(super) const MAX_TTL_MS: u64 = 300_000;

/// Minimum spacing between scheduled delivery attempts.
pub(super) const MIN_ATTEMPT_GAP_MS: u64 = 2_000;

/// Maximum delivery attempts before the request may expire as exhausted.
pub(super) const MAX_ATTEMPTS: u32 = 150;

/// Upper bound for opaque identifier strings in keys and request fields.
pub(super) const MAX_ID_LEN: usize = 256;

/// Upper bound for sealed claim-check locators.
pub(super) const MAX_REF_LEN: usize = 1024;

/// Upper bound for required capability tokens on one request.
pub(super) const MAX_CAPABILITIES: usize = 16;

/// Upper bound for each capability token.
pub(super) const MAX_CAPABILITY_LEN: usize = 128;

pub(super) const MAX_MESSAGE_BYTES: u32 = 2 * 1024;

/// Digest and fingerprint byte length (SHA-256).
pub(super) const DIGEST_LEN: usize = 32;

/// Namespace for deriving stable command ids for enqueue retries.
pub(super) const ENQUEUE_NAMESPACE: Uuid = Uuid::from_bytes([
    0x4e, 0x91, 0x2c, 0x7a, 0x18, 0xd5, 0x4b, 0x6e, 0xa3, 0x09, 0xf1, 0x57, 0x82, 0xc4, 0x6d, 0x0b,
]);

pub(super) const ENQUEUED: &str = "trogon.teams.pending_role.v1.Enqueued";
pub(super) const ATTEMPTED: &str = "trogon.teams.pending_role.v1.Attempted";
pub(super) const ACCEPTED: &str = "trogon.teams.pending_role.v1.Accepted";
pub(super) const EXPIRED: &str = "trogon.teams.pending_role.v1.Expired";
