/// The scope a refused call's line is recorded under.
pub const PERMISSION_TRACE_SCOPE: &str = "permission";

/// How much of a refused query a trace line shows.
pub(super) const MAX_DENIED_QUERY_PREVIEW_BYTES: usize = 160;

/// How long a call keeps running after it was cancelled before the turn stops
/// waiting for it.
///
/// Long enough for a tool that honours cancellation to stop its processes and
/// say what it got done; short enough that one that ignores it does not hold
/// the turn.
pub const DEFAULT_TOOL_CANCEL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
