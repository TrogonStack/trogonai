use std::time::Duration;

/// Room left in each message for its subject and the headers this store adds.
pub(crate) const RECORD_OVERHEAD_BYTES: usize = 4 * 1024;

/// How often an operation re-reads the head after another write moved it
/// before giving up as unavailable.
pub(crate) const MAX_ATTEMPTS: usize = 16;

/// How long a load waits for the next tail event before giving up.
pub(crate) const TAIL_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The record subject token of an appended event.
pub(crate) const EVENT_TOKEN: &str = "e";
/// The record subject token of a checkpoint snapshot.
pub(crate) const SNAPSHOT_TOKEN: &str = "s";
/// The record subject token of a journal's worker authority.
pub(crate) const AUTHORITY_TOKEN: &str = "a";
/// The subject token under which blobs are kept, outside the record wildcard.
pub(crate) const BLOB_TOKEN: &str = "b";

/// The writer epoch a record was written under.
pub(crate) const EPOCH_HEADER: &str = "Trogon-Journal-Epoch";
/// The journal sequence of the prefix a record leaves durable.
pub(crate) const SEQUENCE_HEADER: &str = "Trogon-Journal-Sequence";
/// The stream sequence of the journal's current authority record.
pub(crate) const AUTHORITY_HEADER: &str = "Trogon-Journal-Authority";
/// The cursor and digest of the most recent append, for exact retries.
pub(crate) const RETRY_HEADER: &str = "Trogon-Journal-Retry";
/// The server-side guard's subject, so one guard covers every record subject.
pub(crate) const EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT: &str = "Nats-Expected-Last-Subject-Sequence-Subject";

/// Claim receipts one journal's authority retains, as the native store does.
pub(crate) const MAX_RECEIPTS: usize = 4096;

/// How long a synchronous authority check waits for the store before it
/// refuses as unavailable.
pub(crate) const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// Journals whose last authority one store handle keeps decoded.
pub(crate) const MAX_CACHED_AUTHORITIES: usize = 1024;

/// How long a revocation waiter backs off before re-reading a journal whose
/// authority was purged under it.
pub(crate) const REREAD_BACKOFF: Duration = Duration::from_millis(20);
