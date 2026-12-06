//! What a terminal request may be as large as.

pub use crate::constants::{
    MAX_AUTHORITY_TEXT_BYTES, MAX_CELL_TEXT_BYTES, MAX_CHECKPOINT_PAYLOAD_BYTES, MAX_COMMAND_BYTES, MAX_DIMENSION,
    MAX_HOST_FRAME_BYTES, MAX_LIST_RESULTS, MAX_MATCH_BYTES, MAX_MONITOR_DEFINITIONS, MAX_RENDER_SNAPSHOT_BYTES,
    MAX_SHELL_PATH_BYTES, MAX_WRITE_BYTES, MAX_WRITE_ITEMS,
};

/// Whether text is something this domain will carry.
///
/// Bounded, not empty, and with no NUL in it: what reaches a terminal reaches a
/// process that reads C strings, where a NUL is not a character but the end of
/// the argument.
#[must_use]
pub fn bounded_text(text: &str, longest: usize) -> bool {
    !text.is_empty() && text.len() <= longest && !text.as_bytes().contains(&0)
}

#[cfg(test)]
mod tests;
