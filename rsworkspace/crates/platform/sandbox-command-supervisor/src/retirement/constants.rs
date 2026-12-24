use crate::constants::MAX_CHILDREN;
use std::time::Duration;

/// Largest marker environment entry a sealed retirement census accepts, in bytes.
pub(super) const RETIRE_MAX_MARKER_BYTES: usize = 4096;
/// Largest number of family tokens a sealed retirement census accepts, matching the supervisor's family
/// bound.
pub(super) const RETIRE_MAX_TOKENS: usize = MAX_CHILDREN + 16;
/// Rounds the descendant walk and the SIGSTOP freeze may take before a sealed retirement census is
/// unproven.
pub(super) const RETIRE_MAX_ROUNDS: usize = 32;
/// Reads of one process's environment before a census reports it hidden instead of waiting any longer for an
/// `execve` to finish publishing it.
pub(super) const RETIRE_MAX_ENVIRON_READS: usize = 100;
/// Pause between those reads.
pub(super) const RETIRE_ENVIRON_PAUSE: Duration = Duration::from_millis(1);
/// SIGKILL passes over the family before survivors make a sealed retirement census unconfirmed.
pub(super) const RETIRE_MAX_PASSES: usize = 20;
/// Pause between a sealed retirement census's kill passes.
pub(super) const RETIRE_PASS_PAUSE: Duration = Duration::from_millis(100);
/// The kernel's flag for a kernel thread in the stat flags field.
pub(super) const PF_KTHREAD: u64 = 0x0020_0000;
