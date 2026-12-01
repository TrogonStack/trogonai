use trogonai_harness_contracts::{ToolError, ToolOutcome};

/// The text a failed call gave the model, whichever way it failed;
/// panics with `why` when the call succeeded or failed another way.
pub(crate) fn failure_text(result: Result<ToolOutcome, ToolError>, why: &str) -> String {
    match result {
        Err(ToolError::Failed(reason) | ToolError::Reported { message: reason, .. }) => reason,
        _ => panic!("{why}"),
    }
}

/// The words a refused call gave the model, without the label a variant adds
/// when it is displayed.
pub(crate) fn refusal_text(error: &ToolError) -> &str {
    match error {
        ToolError::InvalidArguments(text)
        | ToolError::Denied(text)
        | ToolError::Unsupported(text)
        | ToolError::Failed(text) => text,
        ToolError::Reported { message, .. } => message,
        ToolError::Cancelled => "cancelled",
    }
}
