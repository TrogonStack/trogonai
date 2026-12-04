use std::sync::OnceLock;
use std::time::Duration;

use super::ShellSnapshots;

/// How long a capture may take before it counts as failed.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// How much a capture may print before it counts as failed.
pub const MAX_CAPTURE_BYTES: usize = 8 * 1024 * 1024;

/// How long a fallback notice may be.
pub const MAX_NOTICE_BYTES: usize = 256;

pub(super) const WAIT_TICK: Duration = Duration::from_millis(25);

pub(super) const TRACE_SCOPE: &str = "core";

pub(super) static INSTALLED: OnceLock<ShellSnapshots> = OnceLock::new();
