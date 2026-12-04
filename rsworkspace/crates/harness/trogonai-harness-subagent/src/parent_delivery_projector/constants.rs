use super::*;

/// What a trace line from here is filed under.
pub(super) const TRACE_SCOPE: &str = "subagent";

/// What the parent's own turn is called as a reader of its children's records.
pub(super) const PARENT_MODEL: &str = "rust-parent-model";

/// The most deliveries one parent turn takes in, across every child.
pub(super) const PARENT_TURN_LIMIT: usize = MAX_DELIVERY_PAGE;

/// The most slots the relationship walk reads in one turn.
///
/// The migration pass that fills the index runs first and out of the same
/// budget, so what the walk may spend is what that pass left.
pub(super) const PARENT_RELATIONSHIP_SCAN_LIMIT: usize = MAX_CANDIDATE_READS - RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT;
