//! Where a tool call's terminal action is shown from.

use trogonai_harness_types::ToolCall;

use crate::prompt::context::AcpContext;

impl<Transport> AcpContext<Transport> {
    /// The path or session label a finished terminal tool should display.
    #[must_use]
    pub fn resolve_tool_action_display_target(&self, _call: &ToolCall) -> Option<String> {
        None
    }
}
