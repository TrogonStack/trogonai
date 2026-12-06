//! Constants of this module.

/// The client system prompt may not exceed this many bytes once its content
/// blocks are joined.
pub const MAX_BYTES: usize = 64 * 1024;

pub(crate) const FILE_NAME: &str = "system-prompt.txt";

pub(crate) const BLOCK_SEPARATOR: &str = "\n\n";
