//! What a finished tool call shows the person watching.

use trogonai_harness_agent::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use trogonai_harness_contracts::failure::{is_permission_denied, is_review_held};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_text::{is_model_safe, prefix_by_bytes};

mod constants;
use constants::{ACP_TRACE_SCOPE, MAX_UPDATE_CONTENT_BYTES};

/// What a client is shown for `result`, in place of its whole output.
#[must_use]
pub fn tool_update_content_text<'result>(result: &'result ToolExecutionResult, tracer: &Tracer) -> &'result str {
    if !is_model_safe(result.model_output.as_bytes()) {
        trace_event!(
            tracer,
            ACP_TRACE_SCOPE,
            "tool_update_omitted",
            TraceContext::default(),
            "binary or non-utf8 output bytes={}",
            result.model_output.len()
        );
        return "binary or non-utf8 tool output omitted";
    }
    if result.status == ToolExecutionStatus::Failure
        && (is_permission_denied(&result.model_output) || is_review_held(&result.model_output))
    {
        return &result.model_output;
    }
    prefix_by_bytes(&result.model_output, MAX_UPDATE_CONTENT_BYTES)
}

#[cfg(test)]
mod tests;
