use super::*;

/// The shape of record this runtime writes.
pub(super) const SCHEMA_VERSION: u64 = 3;

/// The shape written before reservations outlived the process that made them.
pub(super) const PROCESS_EPOCH_SCHEMA_VERSION: u64 = 2;

/// The shape written before there were issuance windows at all.
pub(super) const LEGACY_SCHEMA_VERSION: u64 = 1;

/// The most the runtime will read or write for one root.
pub(super) const MAX_RECORD_BYTES: usize = 512 * 1024;

/// The most create operations one root may have in flight at once.
pub(super) const MAX_OUTSTANDING_OPERATIONS: usize = 256;

/// The record's own file name.
pub(super) const RECORD_FILE: &str = "create-operations.json";

/// The file a writer takes to change the record.
pub(super) const LOCK_FILE: &str = "subagent-control.lock";

/// How long a writer waits for the lock before giving up.
pub(super) const LOCK_DEADLINE: Duration = Duration::from_millis(2000);

pub(super) const CURRENT_FIELDS: &[&str] = &[
    "schema_version",
    "root_id",
    "generation",
    "entries",
    "outstanding_operations",
    "identity_epoch_high",
    "legacy_replay_closed",
    "model_replay_floor",
    "human_replay_floor",
    "model_epoch_high",
    "human_epoch_high",
];

pub(super) const PROCESS_EPOCH_FIELDS: &[&str] = &[
    "schema_version",
    "root_id",
    "generation",
    "entries",
    "legacy_replay_closed",
    "model_replay_floor",
    "human_replay_floor",
    "model_epoch_high",
    "human_epoch_high",
];

pub(super) const LEGACY_FIELDS: &[&str] = &["schema_version", "root_id", "generation", "entries"];

pub(super) const ENTRY_FIELDS: &[&str] = &["operation_id", "request_fingerprint", "child_id"];
