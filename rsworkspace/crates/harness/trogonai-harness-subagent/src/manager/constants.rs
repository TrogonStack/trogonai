/// How far up a parent chain the runtime will walk before calling the tree malformed.
pub(super) const MAX_ANCESTRY_DEPTH: usize = 1024;

/// What a trace line from here is filed under.
pub(super) const TRACE_SCOPE: &str = "subagent";
