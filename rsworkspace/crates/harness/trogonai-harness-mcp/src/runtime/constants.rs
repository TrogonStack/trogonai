//! Fixed values for the MCP runtime.

/// How many reachable tools a request for an unknown name is answered with.
pub(super) const NEAREST_TOOLS: usize = 3;

/// Longest unknown name that is searched for, in bytes: past what any tool is
/// named, a "name" is no guess at one.
pub(super) const LONGEST_GUESS_BYTES: usize = 256;
