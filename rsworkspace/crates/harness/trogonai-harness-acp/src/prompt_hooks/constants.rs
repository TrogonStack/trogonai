//! Module constants.

use std::time::Duration;

/// The `_meta.trogonai` field prompt hooks are configured in.
pub const PROMPT_HOOKS_FIELD: &str = "promptHooks";

/// Most hooks one session may configure.
pub const MAX_HOOKS: usize = 8;

/// Timeout a hook gets when its configuration names none.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(2_500);

/// Longest timeout a hook may ask for, so a stuck server cannot hold a turn.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(30);

/// Longest context one hook call may inject; longer text is cut at a
/// character boundary.
pub const MAX_CONTEXT_BYTES: usize = trogonai_harness_contracts::MAX_HOOK_CONTEXT_BYTES;

/// Shortest `wakeEveryMs`, so an idle session cannot hammer its hook server.
pub(super) const MIN_WAKE_EVERY: Duration = Duration::from_millis(250);

/// Longest `wakeEveryMs`.
pub(super) const MAX_WAKE_EVERY: Duration = Duration::from_secs(3_600);

/// How many delivered keys each hook remembers for de-duplication.
pub(super) const MAX_REMEMBERED: usize = 256;

/// Most wake results held for a turn that has not started yet.
pub(super) const MAX_PENDING: usize = 16;

/// The pointer the Claude Code hook-output contract puts context at.
pub(super) const HOOK_OUTPUT_CONTEXT: &str = "/hookSpecificOutput/additionalContext";

pub(super) const VARIABLES: [&str; 4] = ["session_id", "turn_id", "prompt_id", "hook_point"];
