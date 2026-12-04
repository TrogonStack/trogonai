//! Constants for the `ask::subagent_child` module.

/// The identity a child's own tool bundle is assembled under before any real
/// call arrives.
///
/// Mirrors `trogonai_harness_acp::prompt::subagent_child::CHILD_TOOL_WORLD_CALL_ID`: only
/// the id is read while [`AskContext::tool_machine`] builds the dispatcher
/// and context a child's calls run against, and every real call gets its
/// own id from the runtime.
pub(super) const CHILD_TOOL_WORLD_CALL_ID: &str = "ask_subagent_child_tool_world";
