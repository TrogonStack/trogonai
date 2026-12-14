/// What the style is called.
pub const STYLE_NAME: &str = "Pi";

/// The reasoning effort Pi asks for when the model offers the choice.
pub const PI_REASONING: &str = "medium";

/// Everything Pi tells the model before the workspace's own guidance.
pub const PI_SYSTEM_PROMPT: &str = "You are a coding agent working in the repository at the current directory. You have four tools: read a file, run a bash command, edit a file by replacing exact text, and write a whole file. Prefer reading before editing, keep changes small, and verify them by running the project's own checks. When you are done, reply briefly with what you changed.";

/// The guidance files Pi reads, in the order it prefers them.
pub const PI_INSTRUCTION_FILES: [&str; 5] = ["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];

/// The tokens of the model's window Pi keeps free: once a turn's last request
/// reaches the window less this many, the older history is summarized.
pub const PI_SUMMARY_RESERVE: u32 = 16_384;

/// Recent tokens Pi keeps unsummarized when older history is compacted.
pub const PI_KEEP_RECENT: u32 = 20_000;
