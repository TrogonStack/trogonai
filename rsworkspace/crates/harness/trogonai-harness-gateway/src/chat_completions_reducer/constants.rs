pub(super) const MAX_SELECTED_TOOLS: usize = 256;

pub(super) const MAX_NAME_BYTES: usize = 128;

pub(super) const MAX_JSON_DEPTH: usize = 64;

pub(super) const REASONING_FIELDS: [&str; 2] = ["reasoning", "reasoning_content"];

pub(super) const ASSOCIATION_FIELD: &str = "_tool_call_ids";

/// How much of a provider's own error message is kept. The message reaches a
/// person and a log; an unbounded one would let a provider fill both.
pub(crate) const MAX_ERROR_DETAIL_BYTES: usize = 1024;
