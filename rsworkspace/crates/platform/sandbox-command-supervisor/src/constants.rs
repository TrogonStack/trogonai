pub const VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub const MAX_DATA_BYTES: usize = 4096;
pub const MAX_CHILDREN: usize = 4096;
pub const MAX_ENV_BYTES: usize = 65536;
pub const MAX_ARGUMENT_BYTES: usize = 512 * 1024;
pub const DEFAULT_RELEASE_TIMEOUT_MS: u64 = 30_000;
pub const MAX_RELEASE_TIMEOUT_MS: u64 = 60_000;
pub const MAX_COMMAND_TIMEOUT_MS: u64 = 365 * 24 * 60 * 60 * 1000;

/// Largest marker environment entry a sealed retirement census accepts, in bytes.
pub(crate) const RETIRE_MAX_MARKER_BYTES: usize = 4096;
/// Largest number of family tokens a sealed retirement census accepts, matching the supervisor's family
/// bound.
pub(crate) const RETIRE_MAX_TOKENS: usize = MAX_CHILDREN + 16;
/// Rounds the descendant walk and the SIGSTOP freeze may take before a sealed retirement census is
/// unproven.
pub(crate) const RETIRE_MAX_ROUNDS: usize = 32;
/// SIGKILL passes over the family before survivors make a sealed retirement census unconfirmed.
pub(crate) const RETIRE_MAX_PASSES: usize = 20;
/// Pause between a sealed retirement census's kill passes.
pub(crate) const RETIRE_PASS_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);
