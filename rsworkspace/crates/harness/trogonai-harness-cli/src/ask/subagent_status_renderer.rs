//! Renders live subagent status lines for interactive `trogonai-agent ask` turns.

use trogonai_harness_host::HttpTransport;
use trogonai_harness_output::status_line::{SUBAGENT_STATUS_WIDTH, StatuslineItems, build_session_status_line};
use trogonai_harness_types::{ModelId, SubagentStatus, SubagentStatusRenderer};
use trogonai_harness_workspace::StatuslineIdentitySnapshot;

use super::run::AskContext;

/// Renders subagent status using the active turn's statusline preferences.
pub(crate) struct AskSubagentStatusRenderer<'turn, 'ctx, T: HttpTransport + Clone + 'static> {
    ctx: &'turn AskContext<'ctx, T>,
}

impl<'turn, 'ctx, T: HttpTransport + Clone + 'static> AskSubagentStatusRenderer<'turn, 'ctx, T> {
    /// Binds the renderer to one turn-scoped context.
    #[must_use]
    pub(crate) const fn new(ctx: &'turn AskContext<'ctx, T>) -> Self {
        Self { ctx }
    }

    fn statusline_items<'a>(
        &self,
        status: &'a SubagentStatus,
        identity: &'a StatuslineIdentitySnapshot,
    ) -> StatuslineItems<'a> {
        let ctx = self.ctx;
        StatuslineItems {
            workspace_label: if ctx.statusline_workspace {
                identity.workspace_label.as_str()
            } else {
                ""
            },
            git_branch: if ctx.statusline_workspace {
                identity.git_branch.as_deref()
            } else {
                None
            },
            sandbox_label: None,
            context_used: if ctx.statusline_context { status.input_tokens } else { 0 },
            context_total: if ctx.statusline_context {
                status.context_window
            } else {
                None
            },
            session_title: if ctx.statusline_session {
                status.session_title.as_deref()
            } else {
                None
            },

            // A subagent line describes the child's turn, not the account.
            plan_limit: None,
        }
    }
}

impl<T: HttpTransport + Clone + 'static> SubagentStatusRenderer for AskSubagentStatusRenderer<'_, '_, T> {
    fn render<'buf>(&self, buf: &'buf mut [u8], status: &SubagentStatus) -> &'buf str {
        let ctx = self.ctx;
        let identity = ctx.statusline_identity.borrow().snapshot();
        let model_supports_effort = ModelId::new(&status.model)
            .map(|model| {
                trogonai_harness_gateway::capabilities::CapabilityResolver::available(
                    ctx.capability_resolver.as_ref(),
                    &model,
                )
                .reasoning()
                .is_supported()
            })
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
