//! Constants of this module.

/// The identity a child's own tool bundle is assembled under before any real
/// call arrives.
///
/// Mirrors [`crate::prompt::tool_world::ADMISSION_CALL_ID`], which the parent
/// turn's own assembly uses the same way: only the id is read while
/// [`AcpContext::tool_machine`] builds the dispatcher and context a child's
/// calls run against, and every real call gets its own id from the runtime.
pub(crate) const CHILD_TOOL_WORLD_CALL_ID: &str = "acp_subagent_child_tool_world";
