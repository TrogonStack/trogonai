/// The `error.type` of a body written for a call that was refused.
pub const PERMISSION_DENIED_TYPE: &str = "tool_permission_denied";

/// The `error.type` of a body written for a call held by safety review.
pub const REVIEW_HELD_TYPE: &str = "tool_review_held";

/// The `error.type` of a body written for a call that ran and failed.
pub const EXECUTION_FAILED_TYPE: &str = "tool_execution_failed";

/// The `error.code` of a body written for a call whose fields were wrong.
pub const INVALID_ACTION_FIELDS_CODE: &str = "invalid_action_fields";

/// The name an MCP elicitation that ran out of time is reported under.
///
/// Named here because the message and the suggestion for it are here. The MCP
/// runtime raises it, and the two of them have to agree on the spelling for the
/// model to be told what actually happened rather than that a tool failed.
pub const MCP_INPUT_TIMED_OUT: &str = "McpInputTimedOut";

/// The name an MCP call invalidated by an authority change is reported under.
pub const MCP_AUTHORITY_CHANGED: &str = "McpAuthorityChanged";

/// The sentences an adapter writes when it could not do what was asked.
///
/// Carried across as they stand. They are matched by prefix rather than parsed,
/// so a sentence that starts the same way and means something else would be
/// classified with them, which is why the list is exact and not a pattern.
pub(super) const ADAPTER_FAILURE_PREFIXES: [&str; 5] = [
    "Unsupported tool:",
    "read_file failed:",
    "edit_file failed:",
    "open_url not supported",
    "failed to open ",
];
