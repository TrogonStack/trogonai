/// The most prior tool results one review may carry.
pub const MAX_PRIOR_TOOL_RESULT_ENTRIES: usize = 16;

/// The largest one field of a prior result may be, in bytes.
pub const MAX_PRIOR_TOOL_RESULT_FIELD_BYTES: usize = 512;

/// The largest one result's content may be, in bytes.
pub const MAX_PRIOR_TOOL_RESULT_CONTENT_BYTES: usize = 1024;

/// The largest the whole prior-result block may be, in bytes.
pub const MAX_PRIOR_TOOL_RESULT_EVIDENCE_BYTES: usize = 8 * 1024;
