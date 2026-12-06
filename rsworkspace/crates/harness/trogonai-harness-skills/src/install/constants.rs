use std::time::Duration;

/// How many times a transaction directory name is tried before giving up.
pub const TRANSACTION_ATTEMPTS: usize = 8;

/// How long an install waits for another one to finish with the same skill.
pub const LOCK_DEADLINE: Duration = Duration::from_millis(2_000);

/// The directory the per-skill install locks live in.
pub const LOCK_DIR_NAME: &str = ".skill-install-locks";

/// The file every skill directory is recognised by.
pub const SKILL_FILE: &str = "SKILL.md";

/// What `/skills path` says about where skills come from.
///
/// The managed root is the one directory this side writes to; everything else
/// a session can see was found rather than installed, and a person asking where
/// their skills are needs to be told all three halves: the product's own
/// workspace roots, the directory an install writes to, and the conventions
/// borrowed from other tools.
pub(super) const WORKSPACE_ROOTS_NOTICE: &str =
    "trogonai-agent workspace roots are auto-discovered from .trogonai-agent/skills and skills/.";

/// The compatibility half of the same answer.
pub(super) const ROOTS_NOTICE: &str =
    "compatibility roots are auto-discovered from workspace and home (.opencode/.codex/.claude/.agents/.claw).";

/// What `/skills` accepts.
pub(super) const USAGE_NOTICE: &str = "usage: /skills [list|add|install|show|create|remove|path] [name|url|path]";
