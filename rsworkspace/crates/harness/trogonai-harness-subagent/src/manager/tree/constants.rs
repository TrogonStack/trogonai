use super::*;

/// How many index slots one snapshot may read.
pub const MAX_SNAPSHOT_RELATIONSHIP_READS: usize = MAX_CANDIDATE_READS;

/// How many passes at moving old-format children one snapshot may take.
pub const MAX_SNAPSHOT_MIGRATION_PAGES: usize = 4;

/// How much cursor text a snapshot will read.
pub(super) const MAX_TREE_CURSOR_BYTES: usize = 64 * 1024;

/// How many diagnostics one snapshot carries before it stops keeping them.
pub(super) const MAX_SNAPSHOT_DIAGNOSTICS: usize = MAX_PAGE_LIMIT;

/// What the cursor text starts with.
pub(super) const TREE_CURSOR_PREFIX: &str = "v2:";

/// How many characters one frame takes in the cursor text.
pub(super) const TREE_CURSOR_FRAME_BYTES: usize = 33;
