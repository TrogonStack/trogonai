//! Live subagent progress rows during managed execution.

use trogonai_harness_tooling::subagent_label::{SubagentActionState, format_subagent_plain_action, subagent_action};
use trogonai_harness_types::{SubagentStatus, SubagentStatusRenderer, ToolCall, ToolLifecycleEvent, ToolLifecycleId};

use crate::tool_presentation::ToolLifecycleSink;

/// Publishes two-line subagent progress against a tool lifecycle row.
pub struct SubagentProgressBridge<'a> {
    call: &'a ToolCall,
    lifecycle_id: ToolLifecycleId,
    renderer: &'a dyn SubagentStatusRenderer,
    rows: &'a dyn ToolLifecycleSink,
}

impl<'a> SubagentProgressBridge<'a> {
    /// Builds a bridge when every seam is available.
    #[must_use]
    pub fn new(
        call: &'a ToolCall,
        lifecycle_id: ToolLifecycleId,
        renderer: &'a dyn SubagentStatusRenderer,
        rows: &'a dyn ToolLifecycleSink,
    ) -> Self {
        Self {
            call,
            lifecycle_id,
            renderer,
            rows,
        }
    }
}

impl SubagentProgressBridge<'_> {
    /// Publishes one live status sample to the tool lifecycle row.
    pub fn publish(&self, status: &SubagentStatus) {
        let mut rendered = status.clone();
        rendered.session_title = derived_subagent_session_title(self.call);
        let mut status_buf = [0_u8; 256];
        let status_line = self.renderer.render(&mut status_buf, &rendered);
        if status_line.is_empty() {
            return;
        }
        let Some(first_line) = format_subagent_plain_action(self.call, SubagentActionState::Active) else {
            return;
        };
        let row = format!("● {first_line}\n  {status_line}");
        let _ = self.rows.push(ToolLifecycleEvent::Progress {
            id: self.lifecycle_id.clone(),
            text: row,
        });
    }
}

/// Derives the session title from the current request identity only.
fn derived_subagent_session_title(call: &ToolCall) -> Option<String> {
    subagent_action(call, SubagentActionState::Identity).map(|action| action.label)
}

#[cfg(test)]
mod tests;
