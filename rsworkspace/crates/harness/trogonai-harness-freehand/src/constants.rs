/// What the style is called.
pub const STYLE_NAME: &str = "FreeHand";

/// The reasoning effort FreeHand asks for when the model offers the choice.
pub const FREEHAND_REASONING: &str = "high";

/// The most steps one prompt may take before the turn stops.
pub const FREEHAND_STEP_LIMIT: usize = 1_000;

/// The tokens of a known window FreeHand keeps free before fallback
/// compaction runs.
pub const FREEHAND_SUMMARY_RESERVE: u32 = 16_384;

/// Recent tokens FreeHand keeps unsummarized when fallback compaction runs.
pub const FREEHAND_KEEP_RECENT: u32 = 20_000;
