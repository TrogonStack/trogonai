/// What the style is called.
pub const STYLE_NAME: &str = "Pi";

/// Everything Pi tells the model before the workspace's own guidance.
pub const PI_SYSTEM_PROMPT: &str = "You are a coding agent working in the repository at the current directory. You have four tools: read a file, run a bash command, edit a file by replacing exact text, and write a whole file. Prefer reading before editing, keep changes small, and verify them by running the project's own checks. When you are done, reply briefly with what you changed.";

/// The guidance files Pi reads, in the order it prefers them.
pub const PI_INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// The tokens of the model's window Pi keeps free: once a turn's last request
/// reaches the window less this many, the older history is summarized.
pub const PI_SUMMARY_RESERVE: u32 = 16_384;
