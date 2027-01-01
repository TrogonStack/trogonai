use super::*;

/// The schema version the runtime writes.
pub(super) const SCHEMA_VERSION: u64 = 6;

/// The first version whose messages are stored base64-encoded.
pub(super) const BASE64_DELIVERY_SCHEMA_VERSION: u64 = 5;

/// The version written under the capacity contract before this one.
pub(super) const PREVIOUS_CAPACITY_SCHEMA_VERSION: u64 = 4;

/// The last version written before a record was held to a capacity contract.
pub(super) const PRE_CAPACITY_SCHEMA_VERSION: u64 = 3;

/// The version whose issuance epochs were only ever local to one process.
pub(super) const PROCESS_EPOCH_SCHEMA_VERSION: u64 = 2;

/// The oldest version still readable.
pub(super) const LEGACY_SCHEMA_VERSION: u64 = 1;

/// The most one communication record may hold.
pub const MAX_RECORD_BYTES: usize = 512 * 1024;

/// What the ceiling holds back for the mutation that follows a full record.
pub const MUTATION_RESERVE_BYTES: usize = 64 * 1024;

/// The most a record held to the capacity contract may canonically encode to.
pub const MAX_CANONICAL_RECORD_BYTES: usize = MAX_RECORD_BYTES - MUTATION_RESERVE_BYTES;

/// What the contract leaves for a record's own bookkeeping.
pub const METADATA_BUDGET_BYTES: usize = 32 * 1024;

/// What the contract leaves for the deliveries a record retains.
pub const RETAINED_DELIVERY_BUDGET_BYTES: usize = MAX_RETAINED_DELIVERY_CANONICAL_BYTES;

/// What the contract leaves for the mutation after the one that filled it.
pub const SUBSEQUENT_MUTATION_BUDGET_BYTES: usize = MAX_RETAINED_DELIVERY_CANONICAL_BYTES;

const _: () = assert!(
    MAX_IRREDUCIBLE_CANONICAL_BYTES
        + METADATA_BUDGET_BYTES
        + RETAINED_DELIVERY_BUDGET_BYTES
        + SUBSEQUENT_MUTATION_BUDGET_BYTES
        <= MAX_CANONICAL_RECORD_BYTES,
    "the capacity contract has to leave room for everything it promises"
);

/// What the record is filed under.
pub(super) const RECORD_FILE: &str = "communication.json";

/// What the lock over the record is filed under.
pub(super) const LOCK_FILE: &str = "subagent-control.lock";

/// How long a writer waits for whoever holds the lock.
pub(super) const LOCK_DEADLINE: Duration = Duration::from_millis(2000);

pub(super) const RECORD_FIELDS: &[&str] = &["schema_version", "ledger"];

pub(super) const LEDGER_FIELDS: &[&str] = &[
    "session_id",
    "capacity_version",
    "generation",
    "next_sequence",
    "deliveries",
    "cursors",
    "retention_targets",
    "work_notifications",
    "approvals",
    "parent_turn_evicted_through",
    "authority_generation",
    "authority_grants",
    "legacy_operation_replay_closed",
    "model_replay_floor",
    "human_replay_floor",
    "model_epoch_high",
    "human_epoch_high",
];

pub(super) const DELIVERY_FIELDS: &[&str] = &[
    "sequence",
    "revision",
    "id",
    "source_id",
    "target_id",
    "work_id",
    "operation_id",
    "timestamp_ms",
    "payload",
];

pub(super) const CURSOR_FIELDS: &[&str] = &[
    "consumer_id",
    "target_id",
    "projection",
    "acknowledged_sequence",
    "partial_message_sequence",
    "partial_message_offset",
    "stale",
];

pub(super) const RETENTION_TARGET_FIELDS: &[&str] =
    &["target_id", "human_evicted_through", "parent_turn_evicted_through"];

pub(super) const WORK_NOTIFICATION_FIELDS: &[&str] = &["work_id", "policy", "started_at_ms", "next_due_ms", "stopped"];

pub(super) const POLICY_FIELDS: &[&str] = &[
    "terminal",
    "milestones",
    "report_interval_ms",
    "report_duration_ms",
    "stop_conditions",
];

pub(super) const TERMINAL_EVENT_FIELDS: &[&str] = &["completed", "failed", "cancelled"];

pub(super) const APPROVAL_FIELDS: &[&str] = &[
    "id",
    "kind",
    "child_id",
    "root_id",
    "work_id",
    "relationship",
    "prepared_fingerprint",
    "identity_fingerprint",
    "label",
    "explanation",
    "command",
    "repository_git_programs",
    "file",
    "grants",
    "requires_grant_review",
    "status",
    "created_at_ms",
    "resolved_at_ms",
    "resolved_revision",
];

pub(super) const RELATIONSHIP_FIELDS: &[&str] = &["action", "prospective_parent_id", "operation_id"];

pub(super) const GRANT_FIELDS: &[&str] = &["tool_name", "target_path", "target_matching"];

pub(super) const ENVELOPE_FIELDS: &[&str] = &["encoding", "data"];

pub(super) const FILE_FIELDS: &[&str] = &["kind", "intent", "preview", "scope"];

pub(super) const PREVIEW_FIELDS: &[&str] = &[
    "path",
    "path_basename_start",
    "path_source_truncated",
    "lines",
    "additions",
    "deletions",
    "truncated",
];

pub(super) const PREVIEW_LINE_FIELDS: &[&str] = &["op", "old_line", "new_line", "text"];

pub(super) const INTERVAL_FIELDS: &[&str] = &["state", "coalesced_ticks"];

pub(super) const TOOL_ACTIVITY_FIELDS: &[&str] = &["tool_name", "phase"];
