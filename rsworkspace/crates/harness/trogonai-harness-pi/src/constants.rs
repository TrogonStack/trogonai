use trogonai_harness_agent::runtime_config::SummaryPrompt;

/// What the style is called.
pub const STYLE_NAME: &str = "Pi";

/// The reasoning effort Pi asks for when the model offers the choice.
pub const PI_REASONING: &str = "medium";

/// Pi's untagged default preamble, before tool and workspace sections.
pub const PI_SYSTEM_PROMPT: &str = crate::wording::preamble();

/// The guidance files Pi reads, in the order it prefers them.
pub const PI_INSTRUCTION_FILES: [&str; 5] = ["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];

/// The tokens of the model's window Pi keeps free: once a turn's last request
/// reaches the window less this many, the older history is summarized.
pub const PI_SUMMARY_RESERVE: u32 = 16_384;

/// Recent tokens Pi keeps unsummarized when older history is compacted.
pub const PI_KEEP_RECENT: u32 = 20_000;

pub(super) const SUMMARY: SummaryPrompt = crate::wording::summary();
pub(super) const ACTIVE_SUMMARY: SummaryPrompt = crate::wording::active_summary();
