/// What a trace line from here is filed under.
pub(super) const TRACE_SCOPE: &str = "subagent";

/// How far up a chain of parents a walk goes before calling it a loop.
pub(super) const MAX_ANCESTRY_DEPTH: usize = 1024;
