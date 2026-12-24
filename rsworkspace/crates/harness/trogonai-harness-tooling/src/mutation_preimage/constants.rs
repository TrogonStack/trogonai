pub(super) const NOT_A_REGULAR_FILE: &str = "file mutation preparation failed: target is not a regular file";

pub(super) const PREIMAGE_TOO_LARGE: &str =
    "file mutation preparation failed: preimage exceeds the 16 MiB preparation limit";

/// What the model is told when the approved file cannot be read as text.
pub const UNREADABLE_PREIMAGE: &str = "file mutation preparation failed: unable to read the approved preimage";
