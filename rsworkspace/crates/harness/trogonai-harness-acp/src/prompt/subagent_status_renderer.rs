//! Renders live subagent status lines for ACP parent turns.

use std::cell::RefCell;
use std::rc::Rc;

use trogonai_harness_gateway::capabilities::CapabilityResolver;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_output::status_line::{SUBAGENT_STATUS_WIDTH, StatuslineItems, build_session_status_line};
use trogonai_harness_types::{ModelId, SubagentStatus, SubagentStatusRenderer};
use trogonai_harness_workspace::StatuslineIdentitySnapshot;

use crate::prompt::context::AcpContext;

/// Renders subagent status for one ACP parent turn, borrowing the turn only
/// while one line is rendered.
pub(crate) struct AcpSubagentStatusRenderer<T: HttpTransport + Clone + 'static> {
    turn: Rc<RefCell<AcpContext<T>>>,
}

impl<T: HttpTransport + Clone + 'static> AcpSubagentStatusRenderer<T> {
    /// A renderer over the turn's shared context.
    #[must_use]
    pub(crate) const fn new(turn: Rc<RefCell<AcpContext<T>>>) -> Self {
        Self { turn }
    }

    fn statusline_items<'a>(
        &self,
        status: &'a SubagentStatus,
        identity: &'a StatuslineIdentitySnapshot,
    ) -> StatuslineItems<'a> {
        StatuslineItems {
            workspace_label: identity.workspace_label.as_str(),
            git_branch: identity.git_branch.as_deref(),
            sandbox_label: None,
            context_used: status.input_tokens,
            context_total: status.context_window,
            session_title: status.session_title.as_deref(),
            // A subagent line describes the child's turn, not the account.
            plan_limit: None,
        }
    }
}

impl<T: HttpTransport + Clone + 'static> SubagentStatusRenderer for AcpSubagentStatusRenderer<T> {
    fn render<'buf>(&self, buf: &'buf mut [u8], status: &SubagentStatus) -> &'buf str {
        let Ok(ctx) = self.turn.try_borrow() else {
            return "";
        };
        let identity = ctx.statusline_identity().borrow().snapshot();
        let model_supports_effort = ModelId::new(&status.model)
            .map(|model| ctx.available(&model).reasoning().is_supported())
            .unwrap_or(false);
        let line = build_session_status_line(
            &status.model,
            &status.effort,
            model_supports_effort,
            self.statusline_items(status, &identity),
            SUBAGENT_STATUS_WIDTH,
            buf.len(),
        );
        let end = line.len().min(buf.len());
        buf[..end].copy_from_slice(&line.as_bytes()[..end]);
        std::str::from_utf8(&buf[..end]).unwrap_or("")
    }
}

#[cfg(test)]
mod tests;
