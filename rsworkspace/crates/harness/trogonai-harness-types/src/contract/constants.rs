use std::time::Duration;

/// The longest a contract's goal may be, in bytes.
///
/// The goal is restated to the model on every step, so it is held to the size of
/// a paragraph rather than a document.
pub const MAX_GOAL_BYTES: usize = 4 * 1024;

/// The most acceptance checks one contract may name.
pub const MAX_CHECKS: usize = 32;

/// The most protected patterns one contract may name.
pub const MAX_PROTECTED_PATTERNS: usize = 64;

/// The most arguments one check's command may carry, its program included.
pub const MAX_COMMAND_WORDS: usize = 256;

/// How long a check may run when its contract does not say.
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(600);

/// The longest a check may be allowed to run.
pub const MAX_CHECK_TIMEOUT: Duration = Duration::from_secs(3600);

/// How many completion claims a contract allows when it does not say.
pub const DEFAULT_ATTEMPTS: u8 = 3;

/// The most completion claims a contract may allow.
///
/// Past a handful of failed attempts another one is rarely what changes the
/// outcome, and an unbounded budget would turn a stuck run into a spend.
pub const MAX_ATTEMPTS: u8 = 20;
