use super::*;

/// How many deliveries one child's record retains before the oldest is evicted.
pub const MAX_DELIVERIES: usize = 256;

/// How many readers may hold a cursor into one child's record.
pub const MAX_CONSUMERS: usize = 16;

/// How many targets may carry evidence that something was evicted from under
/// them.
///
/// One per delivery, because in the worst case every delivery went to a
/// different target and every one of them lost something.
pub const MAX_RETENTION_TARGETS: usize = MAX_DELIVERIES;

/// How many approvals one child's record retains.
pub const MAX_APPROVALS: usize = 64;

/// How many reporting timers may run at once for one child.
pub const MAX_ACTIVE_WORK_NOTIFICATIONS: usize = 8;

/// What those timers may cost, written down, all together.
pub const MAX_ACTIVE_WORK_NOTIFICATION_BYTES: usize = 48 * 1024;

/// How many approvals may be waiting on somebody at once.
pub const MAX_LIVE_APPROVALS: usize = MAX_APPROVALS;

/// How many tool grants one child may hold.
pub const MAX_AUTHORITY_GRANTS: usize = MAX_ADMISSION_ITEMS;

/// What every reader's cursor may cost, written down, all together.
pub const MAX_CONSUMER_CURSOR_BYTES: usize = 16 * 1024;

/// What the eviction evidence may cost, written down, all together.
pub const MAX_RETENTION_TARGET_BYTES: usize = 64 * 1024;

/// What one retained delivery may cost, written down.
pub const MAX_RETAINED_DELIVERY_CANONICAL_BYTES: usize = 96 * 1024;

/// Which set of capacity rules a record was written under.
///
/// A record written under an older contract is still readable; it simply is not
/// held to the byte budgets, because the writer that produced it was not.
pub const CAPACITY_CONTRACT_VERSION: u64 = 2;

/// The longest a delivery's content may be.
pub const MAX_DELIVERY_CONTENT_BYTES: usize = MAX_MESSAGE_BYTES;

/// The longest a rendering of what an approval is about may be.
///
/// Wider than a message because an approval may quote a message *and* name two
/// paths, and neither of those is the thing being bounded here.
pub const MAX_APPROVAL_PROJECTION_BYTES: usize = MAX_MESSAGE_BYTES + 2 * MAX_PATH_BYTES + 1024;

/// What the approvals still waiting on somebody may cost, written down, all
/// together.
pub const MAX_LIVE_APPROVAL_BYTES: usize = 192 * 1024;

/// What one child's tool grants may cost, written down, all together.
pub const MAX_AUTHORITY_GRANT_BYTES: usize = 128 * 1024;

/// What everything that cannot be evicted may cost, written down, all together.
///
/// Deliveries are not counted here: the oldest of those can always be dropped to
/// make room. Everything else in the record has to be kept until whatever it
/// stands for is finished, so this is the number that decides whether the record
/// still fits at all.
pub const MAX_IRREDUCIBLE_CANONICAL_BYTES: usize = 224 * 1024;

/// The longest a rendering of deliveries for a parent turn may be.
pub const MAX_TRUSTED_CONTEXT_BYTES: usize = 16 * 1024;

/// The most deliveries one page may hand back.
pub const MAX_DELIVERY_PAGE: usize = MAX_PAGE_LIMIT;
