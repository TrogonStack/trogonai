pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// The most of a command line a running-activity label may show.
pub const MAX_RUN_COMMAND_ACTIVITY_BYTES: usize = 120;

/// How much of a command line is read to fill that many bytes.
///
/// Collapsing whitespace can only shorten, so the worst case is one output
/// byte per input byte and this bound only stops a pathological command from
/// being walked end to end.
pub(super) const MAX_RUN_COMMAND_ACTIVITY_SOURCE_BYTES: usize =
    MAX_RUN_COMMAND_ACTIVITY_BYTES * MAX_RUN_COMMAND_ACTIVITY_BYTES;

/// How much command detail a caller may read for reflow surfaces.
pub const MAX_RUN_COMMAND_REFLOW_BYTES: usize = MAX_RUN_COMMAND_ACTIVITY_SOURCE_BYTES;

/// The label every web search reads under when its tool is not registered.
pub(super) const DEFAULT_SEARCH_QUERY: &str = "web";
