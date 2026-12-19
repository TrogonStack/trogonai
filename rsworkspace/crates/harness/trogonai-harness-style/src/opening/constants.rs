/// Guidance files longer than this are cut in FreeHand openings.
pub(super) const FREEHAND_INSTRUCTION_CHARS: usize = 40_000;

/// Marker that names the complete file after a guidance cut.
pub(super) const TRUNCATION_MARK: &str = "[cut at 40000 characters; complete file:";
