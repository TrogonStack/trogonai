pub(super) const PREVIEW_TOO_LARGE: &str = "file mutation preparation failed: diff preview exceeds preparation limits";

/// What the model is told when the call no longer leads to the target it was
/// approved for.
pub const TARGET_MISMATCH: &str = "file mutation preparation failed: approved target no longer matches the call";
