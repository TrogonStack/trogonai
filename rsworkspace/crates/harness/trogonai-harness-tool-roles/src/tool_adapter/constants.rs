//! Names the tool adapter reports under.

/// The trace scope a component-served call is recorded under.
pub const TOOL_COMPONENT_TRACE_SCOPE: &str = "tool_component";

/// How many calls may wait for the worker thread before a further caller waits
/// for room.
pub(crate) const REQUEST_BACKLOG: usize = 1024;

/// The permission category a component that writes or edits files is filed under.
pub(crate) const EDIT_PERMISSION: &str = "edit";
