/// The guidance files FreeHand reads, in the order it prefers them.
pub const FREEHAND_INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// The tag that wraps guidance placed in front of a prompt.
pub(super) const BLOCK_TAG: &str = "instructions";

/// The heading guidance sits under at the end of a system prompt.
pub(super) const PROJECT_CONTEXT_HEADING: &str = "# Project context";
