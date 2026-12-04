/// How large one trace line may grow before it is truncated.
///
/// Matches `debug_trace.max_trace_line_bytes`.
pub(super) const MAX_TRACE_LINE_BYTES: usize = 64 * 1024;
