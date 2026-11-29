//! Values shared across the background crate.

/// The name the turn-end handler is registered under.
pub const TURN_END_HANDLER: &str = "trogonai.sound.turn_end";

/// The name the attention handler is registered under.
pub const ATTENTION_REQUIRED_HANDLER: &str = "trogonai.sound.attention_required";

/// How many rule sources may be admitted while reconstructing context.
pub const CANDIDATE_LIMIT: usize = 128;

/// How many bytes of rule-file reads may be reserved while reconstructing context.
pub const READ_LIMIT: usize = 64 * 1024 * 1024;

/// Where a chime is written when the environment names no temporary directory.
pub(crate) const DEFAULT_TEMP_DIR: &str = "/tmp";

/// The environment variable naming the directory chimes are written into.
pub(crate) const TEMP_DIR_VARIABLE: &str = "TMPDIR";
