use std::time::Duration;

/// The most one session's own payload may be, across every record and event it
/// owns.
pub const PER_SESSION_PAYLOAD_LIMIT: u64 = 64 * 1024 * 1024;

/// The most every session in a profile may add up to.
pub const PROFILE_PAYLOAD_LIMIT: u64 = 512 * 1024 * 1024;

/// How large one journal segment is before a store rolls to the next.
pub(crate) const DEFAULT_SEGMENT_BYTES: u64 = 1024 * 1024;

/// The most bytes one session record may serialize to.
pub(crate) const MAX_RECORD_BYTES: usize = 1024 * 1024;

/// The most bytes one event may serialize to.
pub(crate) const MAX_EVENT_BYTES: usize = 64 * 1024;

/// The most events retained for one session before older ones are evicted.
pub(crate) const EVENT_RETENTION_LIMIT: u64 = 256;

/// The schema version a freshly written [`Record`] carries.
pub(crate) const RECORD_SCHEMA_VERSION: u16 = 2;

/// The schema version a freshly written [`AuthorityWire`] carries.
pub(crate) const AUTHORITY_SCHEMA_VERSION: u16 = 3;

/// The schema version a freshly written [`OwnerCatalogAuthorityWire`] carries.
pub(crate) const OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION: u16 = 2;

/// The schema version a freshly written [`EventWire`] carries.
pub(crate) const EVENT_SCHEMA_VERSION: u16 = 1;

/// The schema version a freshly written [`CloseTransaction`] carries.
pub(crate) const CLOSE_TRANSACTION_SCHEMA_VERSION: u16 = 2;

/// The schema version a freshly written checkpoint header carries.
pub(crate) const CHECKPOINT_SCHEMA_VERSION: u16 = 1;

/// The four bytes that open a checkpoint file, identifying it as one.
pub(crate) const CHECKPOINT_MAGIC: &[u8; 4] = b"TGCP";

/// The fixed size of a checkpoint file's header: magic, schema version,
/// checksum kind, segment, offset, payload length, and a 32-byte checksum.
pub(crate) const CHECKPOINT_HEADER_BYTES: usize = 4 + 2 + 2 + 8 + 8 + 4 + 32;

#[cfg(test)]
pub(crate) const HOME: &str = "/home/p";

pub(crate) const OWNER_IDENTITY_PREFIX: &str = "trogonai-process-v1";

pub(crate) const INSTANCE_BYTES: usize = 16;

/// How many times minting an owner-catalog proof asks for entropy before
/// giving up.
///
/// [`crate::operation`] gives up after eight tries rather than loop forever on a source that
/// only ever answers zeroes; this does the same, for the same reason.
pub(crate) const OWNER_CATALOG_PROOF_ATTEMPTS: usize = 8;

/// Headroom over a session's payload limit for any one file an earlier runtime
/// filed for a terminal: journal and checkpoint headers, records, proofs.
pub(crate) const LEGACY_FILE_SLACK_BYTES: usize = 1 << 20;

/// How long a caller waits to take the lock guarding one owner-catalog entry
/// before giving up.
pub(crate) const OWNER_CATALOG_LOCK_TIMEOUT: Duration = Duration::from_millis(2_000);
