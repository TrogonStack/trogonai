/// What an engine puts before the name of a tool a program calls as
/// `tools.<name>(arguments)`.
///
/// An engine cannot know which tools a turn offers, so it hands every such name
/// to the core, and this is how the core tells one from a name given to
/// `mcp.call`: a name that is neither is then answered with the tools there are.
/// The prefix travels in the name, so the engines' interface stays as it is.
pub const BUILTIN_TOOL_PREFIX: &str = "tools.";
