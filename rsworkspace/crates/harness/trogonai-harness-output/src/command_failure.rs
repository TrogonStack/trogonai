//! What a command says when it could not do the thing it was asked to do.
//!
//! So a failure is a document too, and it carries three things: which command
//! it was, what a person would read, and a stable code a script can branch on.
//! The message is written for a person and may quote back whatever was typed,
//! which is why it goes through JSON escaping and not through concatenation.

use serde::Serialize;

/// A failed command, ready to be rendered.
///
/// Everything is borrowed: the failure is rendered where it happened, and the
/// message is usually a slice of the error that was just formatted.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CommandFailureSnapshot<'a> {
    /// Which command failed, spelled the way its successful document spells it.
    kind: &'a str,
    /// What a person reads.
    #[serde(rename = "error")]
    message: &'a str,
    /// The stable name of what went wrong, for a script to branch on.
    code: &'a str,
}

impl<'a> CommandFailureSnapshot<'a> {
    /// Describes a failure of `kind`, reported as `code`.
    #[must_use]
    pub const fn new(kind: &'a str, message: &'a str, code: &'a str) -> Self {
        Self { kind, message, code }
    }

    /// The one JSON document a failed `--json` run prints.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "serializing strings, numbers and flags into a string cannot fail"
    )]
    pub fn render_json(&self) -> String {
        serde_json::to_string(self).expect("a command failure is always serializable")
    }
}

#[cfg(test)]
mod tests;
