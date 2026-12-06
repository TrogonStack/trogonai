pub(crate) const MAX_MODELS: usize = 32;

pub(crate) const MAX_PENDING_GENERATIONS: usize = 16;

pub(crate) const MAX_PUBLICATION_BACKLOG: usize = 16;

pub(crate) const MAX_USAGE_INCIDENTS: usize = 16;

pub(super) const MAX_ORIGIN_BYTES: usize = 2048;

pub(super) const MAX_TEAM_BYTES: usize = 255;

pub(crate) const MAX_IDENTIFIER_BYTES: usize = 8 * 1024;

/// The ceiling on a persisted snapshot, in bytes.
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;

/// The number of fields the rollback-readable shape has, exactly.
pub(super) const ROLLBACK_FIELDS: usize = 18;

/// The number of fields the current shape has, exactly.
pub(super) const RICH_FIELDS: usize = 23;

pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

pub(super) const INCIDENT_PENDING: &str = "pending";

pub(super) const INCIDENT_INCOMPLETE: &str = "incomplete";
