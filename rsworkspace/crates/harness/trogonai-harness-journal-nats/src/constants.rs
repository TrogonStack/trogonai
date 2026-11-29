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
/// The record subject token of an epoch change.
pub(crate) const FENCE_TOKEN: &str = "f";
/// The subject token under which blobs are kept, outside the record wildcard.
pub(crate) const BLOB_TOKEN: &str = "b";

/// The writer epoch a record was written under.
pub(crate) const EPOCH_HEADER: &str = "Trogon-Journal-Epoch";
/// The journal sequence of the prefix a record leaves durable.
pub(crate) const SEQUENCE_HEADER: &str = "Trogon-Journal-Sequence";
/// The cursor and digest of the most recent append, for exact retries.
pub(crate) const RETRY_HEADER: &str = "Trogon-Journal-Retry";
/// The server-side guard's subject, so one guard covers every record subject.
pub(crate) const EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT: &str = "Nats-Expected-Last-Subject-Sequence-Subject";
