/// The `error_code` every refused isolation is reported under.
///
/// One code rather than one per cause: what the model can do about each is
/// the same choice, run without isolation or have the cause fixed, and the
/// cause itself rides in the refusal's reason.
pub const ISOLATION_UNAVAILABLE: &str = "isolation_unavailable";

/// How many of the parent's uncommitted paths the child's briefing names.
///
/// The record keeps up to [`MAX_REPORTED_PATHS`]; the briefing is read by a
/// model at the top of its first turn, where a long list costs more than it
/// tells.
pub(super) const MAX_BRIEFED_PATHS: usize = 20;

pub(super) const PATH_FIELD: &str = "path";

pub(super) const BRANCH_FIELD: &str = "branch";

pub(super) const BASE_COMMIT_FIELD: &str = "base_commit";

pub(super) const PARENT_ROOT_FIELD: &str = "parent_root";

pub(super) const PARENT_DIRTY_FIELD: &str = "parent_dirty";

pub(super) const PARENT_DIRTY_TRUNCATED_FIELD: &str = "parent_dirty_truncated";

pub(super) const REMOVED_FIELD: &str = "removed";

pub(super) const SUBDIRECTORY_FIELD: &str = "subdirectory";

pub(super) const RECORD_FIELDS: &[&str] = &[
    PATH_FIELD,
    BRANCH_FIELD,
    BASE_COMMIT_FIELD,
    PARENT_ROOT_FIELD,
    PARENT_DIRTY_FIELD,
    PARENT_DIRTY_TRUNCATED_FIELD,
    REMOVED_FIELD,
];

/// [`RECORD_FIELDS`] for a parent working below its repository's top level.
///
/// The subdirectory is written only when there is one, so the record of a
/// parent at the top, and every record written before the field existed,
/// keep exactly the shape they had.
pub(super) const RECORD_FIELDS_IN_SUBDIRECTORY: &[&str] = &[
    PATH_FIELD,
    BRANCH_FIELD,
    BASE_COMMIT_FIELD,
    PARENT_ROOT_FIELD,
    PARENT_DIRTY_FIELD,
    PARENT_DIRTY_TRUNCATED_FIELD,
    REMOVED_FIELD,
    SUBDIRECTORY_FIELD,
];
