/// The most either side of a change may hold.
pub const MAX_CONTENT_BYTES: usize = 16 * 1024 * 1024;

/// The most both sides of a change may hold together.
pub const MAX_TOTAL_CONTENT_BYTES: usize = 32 * 1024 * 1024;

pub(crate) const IDENTITY_CHANGED: &str = "file mutation preparation failed: approved filesystem identity changed";

pub(super) const PREVIEW_TOO_LARGE: &str = "file mutation preparation failed: diff preview exceeds preparation limits";

pub(super) const TOTAL_CONTENT_TOO_LARGE: &str =
    "file mutation preparation failed: content proof exceeds the 32 MiB preparation limit";

pub(super) const POSTIMAGE_TOO_LARGE: &str = "edit_file failed: postimage exceeds the 16 MiB preparation limit";
