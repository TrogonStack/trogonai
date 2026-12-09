//! Registering the subagent tool when an ACP session hosts children.

use std::sync::Arc;

use trogonai_harness_subagent::SubagentProvider;
use trogonai_harness_tooling::{Registry, RegistryError};
use trogonai_harness_tools::subagent::SubagentTool;

/// Installs the subagent tool when `provider` is present.
///
/// `worktrees` offers the `isolation` field. Left off, the schema does not
/// name it and a call asking for a worktree is refused before anything starts.
///
/// # Errors
///
/// Returns [`RegistryError::DuplicateName`] when `registry` already holds a
/// tool under the subagent tool's name.
#[expect(
    clippy::arc_with_non_send_sync,
    reason = "the registry holds tools as `Arc<dyn Tool>`; this one is pinned to the dispatch thread by not being `Send`"
)]
pub(crate) fn register_subagent_tool(
    registry: &mut Registry,
    provider: Arc<dyn SubagentProvider>,
    worktrees: bool,
) -> Result<(), RegistryError> {
    let tool = SubagentTool::new().offering_worktrees(worktrees).managed_by(provider);
    registry.register(Arc::new(tool))
}

#[cfg(test)]
mod tests;
