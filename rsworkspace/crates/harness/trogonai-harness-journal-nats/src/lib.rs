//! Portable session journals kept in NATS JetStream.
//!
//! [`JetStreamJournalStore`] implements the host's [`JournalStore`] on one
//! JetStream stream. Each journal owns three record subjects under
//! `{prefix}.{journal}.*`: appended events (`e`), checkpoint snapshots (`s`)
//! and epoch changes (`f`). Its blobs sit at `{prefix}.{journal}.b.{digest}`,
//! one token deeper, so the record wildcard never matches them.
//!
//! - **One read is the head.** Every record carries the cursor it leaves
//!   durable and the identity of the most recent append, so the last record on
//!   the wildcard is the whole head. Assembling it from several reads can mix
//!   replicas and pair a current guard with a stale epoch.
//! - **One guard fences every record.** Each write sends
//!   `Nats-Expected-Last-Subject-Sequence` against the record wildcard, so an
//!   event, a snapshot, an epoch change or a blob put under an epoch is refused
//!   if any record landed after the head it read.
//! - **Exact retries read back.** The server checks the guard before message
//!   deduplication, so a retry cannot get its original receipt from the
//!   server. The store recognises it from the head instead, including after a
//!   checkpoint.
//! - **A store is bound to one incarnation.** Every publish carries
//!   `Nats-Expected-Stream`. A restore brings back the old stream sequences,
//!   so a guard read before it can match again afterwards. Restore into a new
//!   stream and subject prefix and seal the old stream, as ADR#0059 describes,
//!   and a writer still holding the old store is refused instead.
//!
//! Records larger than [`JournalStore::max_record_bytes`] are refused, and the
//! kernel keeps history turns that would exceed it as blobs instead.
//!
//! This crate implements only [`JournalStore`]. A host that admits workers
//! through `HandoffStore` still needs one for this stream. Until then,
//! [`JetStreamJournalStore::takeover`] advances the epoch directly.

mod constants;
mod jetstream_journal_store;
mod journal_stream_config;
mod journal_stream_name;
mod journal_subject_prefix;
mod record;

pub use jetstream_journal_store::JetStreamJournalStore;
pub use journal_stream_config::JournalStreamConfig;
pub use journal_stream_name::{JournalStreamName, JournalStreamNameError};
pub use journal_subject_prefix::{JournalSubjectPrefix, JournalSubjectPrefixError};
