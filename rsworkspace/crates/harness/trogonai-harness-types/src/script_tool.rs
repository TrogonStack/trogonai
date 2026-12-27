//! Which tool names run a code-mode program.
//!
//! A session, checkpoint or journal written before the tool was renamed holds its calls under
//! the retired name, and so do the permission rules people wrote for it. Everything that has to
//! recognise a program's call asks here instead of matching one name.

mod constants;

pub use constants::{LEGACY_SCRIPT_TOOL_NAME, SCRIPT_TOOL_NAME};

/// Whether `name` is the tool that runs a code-mode program, under its current or retired name.
#[must_use]
pub fn is_script_tool(name: &str) -> bool {
    matches!(name, SCRIPT_TOOL_NAME | LEGACY_SCRIPT_TOOL_NAME)
}

#[cfg(test)]
mod tests;
