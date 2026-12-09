pub(super) const FILTER: &str = "trogonai.board.v1.events.*.issue_relationships.relationships";
pub(super) const SNAPSHOT: &str = "tenant.issue_relationships.v1";
/// NATS header that scopes `Nats-Expected-Last-Subject-Sequence` to every subject matching a filter.
pub(super) const EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT: &str = "Nats-Expected-Last-Subject-Sequence-Subject";
/// Larger graph snapshots are skipped so the KV write stays well under the NATS payload limit; reads replay instead.
pub(super) const MAX_SNAPSHOT_BYTES: usize = 512 * 1024;
