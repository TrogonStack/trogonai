//! Registering the subagent tool once the shared provider exists.

use std::sync::Arc;

use trogonai_harness_host::HttpTransport;
use trogonai_harness_subagent::SubagentProvider;
use trogonai_harness_tooling::Registry;
use trogonai_harness_tools::subagent::SubagentTool;

/// Installs the subagent tool when `provider` is present.
///
/// `worktrees` offers the `isolation` field. Left off, the schema does not
/// name it and a call asking for a worktree is refused before anything starts.
#[expect(
    clippy::arc_with_non_send_sync,
    reason = "the registry holds tools as `Arc<dyn Tool>`; this one is pinned to the dispatch thread by not being `Send`"
)]
pub(crate) fn register_subagent_tool(registry: &mut Registry, provider: Arc<dyn SubagentProvider>, worktrees: bool) {
    let tool = SubagentTool::new().offering_worktrees(worktrees).managed_by(provider);
    #[expect(
        clippy::expect_used,
        reason = "the subagent tool's shipped name is distinct from every other tool's"
    )]
    registry
        .register(Arc::new(tool))
        .expect("the subagent tool has a distinct shipped name");
}

/// Installs the subagent tool for the native transport, offering worktree
/// isolation when `worktrees` is set.
///
/// The native host always runs programs, so the setting alone decides; the
/// runtime still refuses a worktree it cannot make.
pub fn register_native_subagent_tool<T>(
    registry: &mut Registry,
    provider: Arc<super::subagent_provider::AskSubagentProvider<T>>,
    worktrees: bool,
) where
    T: HttpTransport + Clone + 'static,
{
    register_subagent_tool(registry, provider, worktrees);
}

#[cfg(test)]
mod tests;
