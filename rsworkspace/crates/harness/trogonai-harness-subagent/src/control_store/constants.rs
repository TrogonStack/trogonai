use super::*;

/// The schema version the runtime writes.
pub(super) const SCHEMA_VERSION: u64 = 7;

/// The first version whose queue entries carry the root user's own words.
pub(super) const ROOT_CONTEXT_SCHEMA_VERSION: u64 = 6;

/// The first version whose configuration carries a permission mode.
pub(super) const PERMISSION_MODE_SCHEMA_VERSION: u64 = 5;

/// The first version whose issuance epochs are the manager's rather than one
/// process's, and so may be trusted across a restart.
pub(super) const MANAGER_EPOCH_SCHEMA_VERSION: u64 = 4;

/// The version whose issuance epochs were only ever local to one process.
pub(super) const PROCESS_EPOCH_SCHEMA_VERSION: u64 = 3;

/// The oldest version still readable, written before replay had a floor.
pub(super) const LEGACY_SCHEMA_VERSION: u64 = 2;

/// The most one control record may hold.
pub(super) const MAX_RECORD_BYTES: usize = 512 * 1024;

/// What the record is filed under.
pub(super) const RECORD_FILE: &str = "control.json";

/// What the lock over the record is filed under.
pub(super) const LOCK_FILE: &str = "subagent-control.lock";

/// How long a writer waits for whoever holds the lock.
pub(super) const LOCK_DEADLINE: Duration = Duration::from_millis(2000);

pub(super) const COMMON_FIELDS: &[&str] = &[
    "schema_version",
    "child_id",
    "generation",
    "parent_id",
    "mode",
    "configuration",
    "state",
    "archived_from",
    "queue",
    "events",
    "operations",
    "next_event_sequence",
    "notification_cursor",
    "created_at_ms",
    "updated_at_ms",
];

pub(super) const CURRENT_FIELDS: &[&str] = &[
    "schema_version",
    "child_id",
    "generation",
    "parent_id",
    "mode",
    "configuration",
    "state",
    "archived_from",
    "queue",
    "events",
    "operations",
    "next_event_sequence",
    "notification_cursor",
    "events_evicted_through",
    "queue_evicted",
    "legacy_replay_closed",
    "model_replay_floor",
    "human_replay_floor",
    "model_epoch_high",
    "human_epoch_high",
    "created_at_ms",
    "updated_at_ms",
];

pub(super) const CONFIGURATION_FIELDS: &[&str] = &["name", "model", "effort", "permission_mode", "notifications"];

/// The one configuration field a record may leave out, because leaving it out
/// is how a child with full access is written.
pub(super) const ACCESS_FIELD: &str = "access";

pub(super) const ISOLATION_FIELD: &str = "isolation";

/// The one top-level field a record may leave out, because leaving it out is
/// how a child working in its parent's checkout is written.
pub(super) const WORKTREE_FIELD: &str = "worktree";

pub(super) const LEGACY_CONFIGURATION_FIELDS: &[&str] = &["name", "model", "effort", "notifications"];

pub(super) const NOTIFICATION_FIELDS: &[&str] = &[
    "terminal",
    "milestones",
    "report_interval_ms",
    "report_duration_ms",
    "stop_conditions",
];

pub(super) const TERMINAL_FIELDS: &[&str] = &["completed", "failed", "cancelled"];

pub(super) const QUEUE_FIELDS: &[&str] = &[
    "id",
    "source_id",
    "content",
    "root_user_intent_context",
    "root_user_messages",
    "root_user_evidence_complete",
    "status",
    "cancellation_reason",
    "created_at_ms",
];

pub(super) const ROOT_CONTEXT_QUEUE_FIELDS: &[&str] = &[
    "id",
    "source_id",
    "content",
    "root_user_intent_context",
    "status",
    "cancellation_reason",
    "created_at_ms",
];

pub(super) const LEGACY_QUEUE_FIELDS: &[&str] = &[
    "id",
    "source_id",
    "content",
    "status",
    "cancellation_reason",
    "created_at_ms",
];

pub(super) const EVENT_FIELDS: &[&str] = &["sequence", "revision", "id", "timestamp_ms", "kind"];

pub(super) const MESSAGE_QUEUED_FIELDS: &[&str] = &["sequence", "revision", "id", "timestamp_ms", "kind", "message_id"];

pub(super) const RELATIONSHIP_CHANGED_FIELDS: &[&str] = &[
    "sequence",
    "revision",
    "id",
    "timestamp_ms",
    "kind",
    "previous_parent_id",
    "parent_id",
];

pub(super) const LIFECYCLE_CHANGED_FIELDS: &[&str] = &[
    "sequence",
    "revision",
    "id",
    "timestamp_ms",
    "kind",
    "previous",
    "current",
];

pub(super) const WORK_TRANSITION_FIELDS: &[&str] = &[
    "sequence",
    "revision",
    "id",
    "timestamp_ms",
    "kind",
    "work_item_id",
    "previous",
    "current",
    "reason",
];

pub(super) const MILESTONE_EMITTED_FIELDS: &[&str] = &[
    "sequence",
    "revision",
    "id",
    "timestamp_ms",
    "kind",
    "operation_id",
    "source_child_id",
    "target_parent_id",
    "work_item_id",
    "name",
];

pub(super) const OPERATION_FIELDS: &[&str] = &[
    "id",
    "request_fingerprint",
    "fingerprint",
    "code",
    "target_id",
    "identity_source",
    "identity_epoch",
    "generation",
    "event_sequence",
];

pub(super) const LEGACY_OPERATION_FIELDS: &[&str] = &[
    "id",
    "request_fingerprint",
    "fingerprint",
    "code",
    "target_id",
    "generation",
    "event_sequence",
];
