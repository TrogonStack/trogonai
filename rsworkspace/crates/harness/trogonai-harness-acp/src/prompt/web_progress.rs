//! Web search and web fetch progress delivery, and the tool executor a
//! host that cannot run tools hands the turn in place of a real one.
//!
//! `onWebSearchProgress` and `onWebFetchProgress` both take and discard a
//! second `[]const u8` parameter (an id the caller already carries on
//! `progress_ctx.tool_call_id` and never reads a second copy of); per the
//! port's rule that a discarded parameter is not a parameter, neither
//! [`on_web_search_progress`] nor [`on_web_fetch_progress`] has one.

use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use trogonai_harness_types::{ToolCallId, WebFetchProgress, WebSearchProgress};

use crate::prompt::context::AcpContext;

/// Transport context for ACP web search progress.
pub struct AcpWebSearchProgressContext<'ctx, Transport> {
    /// The turn this progress is reported against.
    pub ctx: &'ctx AcpContext<Transport>,
    /// The call this progress belongs to.
    pub tool_call_id: ToolCallId,
}

/// Transport context for ACP web fetch progress.
pub struct AcpWebFetchProgressContext<'ctx, Transport> {
    /// The turn this progress is reported against.
    pub ctx: &'ctx AcpContext<Transport>,
    /// The call this progress belongs to.
    pub tool_call_id: ToolCallId,
}

/// Publishes web search progress without interrupting the search on a failed send.
pub fn on_web_search_progress<Transport>(
    progress_ctx: &AcpWebSearchProgressContext<'_, Transport>,
    progress: &WebSearchProgress,
) {
    let _ = progress_ctx
        .ctx
        .send_web_search_progress(&progress_ctx.tool_call_id, progress);
}

/// See [`on_web_search_progress`] for why a failed send is swallowed rather
/// than reported.
pub fn on_web_fetch_progress<Transport>(
    progress_ctx: &AcpWebFetchProgressContext<'_, Transport>,
    progress: &WebFetchProgress,
) {
    let _ = progress_ctx
        .ctx
        .send_web_fetch_progress(&progress_ctx.tool_call_id, progress);
}

/// Building [`ToolExecutionResult::unavailable_host`] needs no allocator, so the request is
/// unused in full here rather than in part; it stays a parameter so this function's signature
/// matches `trogonai_harness_agent::runtime_deps::ToolExecutor::execute`'s exactly.
pub fn execute_web_tool_call(_request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
    Ok(ToolExecutionResult::unavailable_host())
}

#[cfg(test)]
mod tests;
