pub(super) const FIND: &str = "/usr/bin/find";

/// The most starting points one plan names, as for `ls` operands.
pub(super) const MAX_STARTING_POINTS: usize = 64;

/// The deepest `-maxdepth` or `-mindepth` a plan gives.
pub(super) const MAX_DEPTH: usize = 1_000;
