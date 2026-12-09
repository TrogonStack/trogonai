//! Limits and tunables shared across the interaction runtimes.

use std::time::Duration;

/// The default number of resumable sessions in a page.
pub(crate) const DEFAULT_RESUME_PAGE_LIMIT: usize = 10;

/// Bytes of cancelled command output retained in memory before spilling.
pub const DEFAULT_CANCELLED_COMMAND_REPLAY_INLINE_LIMIT: usize = 64 * 1024;

pub(crate) const SESSION_PICKER_QUERY_CAP: usize = 256;
pub(crate) const SESSION_PICKER_CACHE_TTL: Duration = Duration::from_secs(5);

/// Most file completions retained between keystrokes.
pub const FILE_PICKER_COMPLETION_CAP: usize = 32;

/// The number of recent prompts loaded when an input runtime starts.
pub(crate) const STARTUP_HISTORY_LIMIT: usize = 100;

pub(crate) const YOLO_WARNING_VISIBLE_MS: i64 = 4_000;

pub(crate) const TRACE_TRANSCRIPT_MAX_LINE_BYTES: usize = 300;
pub(crate) const TRACE_TOOL_ARGS_MAX_BYTES: usize = 1_200;

/// Notice shown when an edit would exceed the input limit.
pub(crate) const DECISION_LIMIT: &str = "That edit exceeds the input limit and was not applied.";
