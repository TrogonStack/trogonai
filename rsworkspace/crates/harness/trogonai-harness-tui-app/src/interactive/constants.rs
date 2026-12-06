//! Constants of the interactive application.

use std::time::Duration;

/// The interactive worker's stack.
///
/// Every turn is polled on this one thread, and a turn can nest deeply: a
/// parent's tool runs a subagent's whole turn, whose code-mode program asks
/// the parent about its own calls. The default 2 MiB overflowed on that path
/// in debug builds.
pub(super) const NATIVE_WORKER_STACK_BYTES: usize = 16 * 1024 * 1024;

pub(super) const NATIVE_CLEAR_PROBE_COOLDOWN: Duration = Duration::from_secs(5);

/// The name of the directory a session keeps its image snapshots in.
pub(super) const SESSION_IMAGE_DIR: &str = "images";
