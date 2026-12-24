/// The variables of the runtime's own environment a stdio server is given, as the MCP
/// SDKs give them.
pub(super) const INHERITED_NAMES: &[&str] = &["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"];
