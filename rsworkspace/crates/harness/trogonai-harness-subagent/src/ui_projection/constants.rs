use super::*;

/// What a reader of this projection is called, for cursor bookkeeping.
pub const CONSUMER_ID: &str = "subagent-manager-ui";

/// The most nodes one tree page carries.
pub const MAX_NODES: usize = crate::limits::MAX_PAGE_LIMIT;

/// The most activity entries one node carries.
pub const MAX_ACTIVITY: usize = 16;

/// The most approvals one node carries.
pub const MAX_APPROVALS: usize = 8;

/// The most pending approvals one page carries.
pub const PENDING_APPROVAL_PAGE_LIMIT: usize = 8;

/// The most bytes a projected summary carries before it is cut off.
pub const MAX_SUMMARY_BYTES: usize = 512;

/// The most history turns one child-chat page carries.
pub const CHILD_HISTORY_PAGE_LIMIT: usize = 20;

/// The most child-chat pages the cache keeps at once.
pub const MAX_CHILD_HISTORY_PAGES: usize = 3;

/// The most queued messages one child-chat projection carries.
pub const MAX_CHILD_MESSAGES: usize = 16;

pub(super) const ACTIVE_QUEUE_STATUSES: [QueueStatus; 4] = [
    QueueStatus::Pending,
    QueueStatus::Running,
    QueueStatus::AwaitingApproval,
    QueueStatus::Interrupted,
];
