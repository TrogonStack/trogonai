//! Notices the agent loop shows when repeated failures stop tool execution.

/// Notice shown when repeated identical shell failures stop the tool loop.
pub const REPEATED_SHELL_EXECUTION_FAILURE: &str = "Repeated identical shell failures stopped the tool loop. The failed action was not retried again; inspect the environment or change the action before continuing.";

/// Notice shown when repeated malformed arguments stop the agent loop.
pub const REPEATED_MALFORMED_ARGUMENTS: &str = "Repeated malformed tool arguments stopped the agent loop. The invalid calls were not executed. Continue with a follow-up prompt if needed.";
