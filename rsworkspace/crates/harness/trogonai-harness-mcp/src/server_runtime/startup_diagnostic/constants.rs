/// How much of a sanitized stderr excerpt is shown.
pub(super) const STDERR_DISPLAY_BYTES: usize = 2048;

/// How much of a sanitized rejected-output excerpt is shown.
pub(super) const REJECTED_OUTPUT_DISPLAY_BYTES: usize = 512;

/// Marks where a gap between the kept head and the kept tail was dropped.
pub(super) const GAP_MARKER: &str = "...";
