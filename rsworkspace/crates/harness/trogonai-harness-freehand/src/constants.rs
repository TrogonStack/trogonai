use trogonai_harness_agent::runtime_config::SummaryPrompt;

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

pub(super) const SUMMARY: SummaryPrompt = crate::wording::summary();
pub(super) const ACTIVE_SUMMARY: SummaryPrompt = crate::wording::active_summary();
