pub(crate) const MAX_SELECTED_TOOLS: usize = 256;

pub(super) const MAX_NAME_BYTES: usize = 128;

pub(super) const MAX_HISTORY_ARGUMENTS_BYTES: usize = 1024 * 1024;

pub(super) const MAX_JSON_DEPTH: usize = 64;

pub(super) const MAX_MODEL_BYTES: usize = 1024;

pub(super) const REASONING_FIELDS: [&str; 2] = ["reasoning", "reasoning_content"];

pub(crate) const ASSOCIATION_FIELD: &str = "_tool_call_ids";
