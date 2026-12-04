//! Constants of this module.

pub(crate) const FILE_NAME: &str = "mcp-tool-identities.json";

/// The stored record may not exceed this many bytes.
pub const MAX_BYTES: usize = 256 * 1024;

/// Names past this bound replay without MCP identity.
pub const MAX_ENTRIES: usize = 1024;

/// The longest usable display title, in bytes.
pub(crate) const MAX_TITLE_BYTES: usize = 200;
