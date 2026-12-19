pub(super) const MISSING_OUTPUT: &str =
    "[harness] this tool call has no result: the agent process stopped before it returned";
pub(super) const MISSING_PAIR_ERRORS: &[&str] = &[
    "no tool output found for function call",
    "must be followed by tool messages responding to each",
    "`tool_use` ids were found without `tool_result` blocks",
    "number of function response parts",
    "not the same number of function calls and responses",
];
