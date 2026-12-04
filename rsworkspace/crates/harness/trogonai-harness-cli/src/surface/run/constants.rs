//! Constants for the `surface::run` module.

/// How many bytes a pasted key may hold before the prompt gives up.
pub(super) const MASKED_KEY_LIMIT: usize = 8 * 1024;

/// Usage line for a malformed `--version` invocation.
///
/// `parse.rs` keeps its own copy private to itself for [`super::parse::parse_interactive_launch`]'s own use; this one is the copy [`run_non_interactive_with_deps`] writes.
pub(super) const VERSION_USAGE: &str = "usage: trogonai-agent --version\n";
