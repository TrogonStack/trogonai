//! Every constant the crate names, in one place, so a limit is changed where it is read.

use std::time::Duration;

pub(crate) const AUTH_TRACE_SCOPE: &str = "auth";

pub(crate) const INPUT_TRACE_SCOPE: &str = "input";

/// Bound on how long a fresh-session transition (`/new`, `/clear`,
/// `/reset`) waits for an active turn's worker to go idle before the
/// transition proceeds without a clean cancellation.
///
/// A worker thread still writing a reply when session state is replaced
/// would have its output, or a queued prompt still waiting behind it,
/// routed into the session that replaces the one it belonged to. The wait
/// is bounded so a stalled worker cannot block the command forever.
pub const LIVE_SESSION_WORKER_CANCEL_TIMEOUT: Duration = Duration::from_millis(5_000);

/// Maximum tool names shown in a session assembly record.
pub const SESSION_TOOL_NAME_PREVIEW_MAX: usize = 8;

/// Maximum MCP servers shown in a session assembly record.
pub const SESSION_MCP_SERVER_PREVIEW_MAX: usize = 10;

pub(crate) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

pub(crate) const TRACE_TAIL_BYTES: usize = 6 * 1_024;

pub(crate) const TRACE_MAX_LINES: usize = 80;

pub(crate) const TRACE_COMPACTION_MAX_EVENTS: usize = 24;

pub(crate) const TRACE_TRANSCRIPT_MAX_LINE_BYTES: usize = 300;

/// The most shutdown stages persisted for the next `/trace` report.
pub const LAST_SHUTDOWN_MAX_STAGES: usize = 16;

/// The most bytes of a persisted shutdown report `/trace` will take in.
pub const LAST_SHUTDOWN_REPORT_MAX_BYTES: usize = 64 * 1_024;
