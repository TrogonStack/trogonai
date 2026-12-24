//! The terminal's title bar.
//!
//! Whether a host can back a PTY at all is [`crate::TerminalSupport`]. This is
//! only the strip of text above the session.

use trogonai_harness_types::ModelId;

/// Sets what the terminal calls itself.
///
/// Mirrors `host.TerminalTitle`. Nothing here reports failure, and that is the
/// point: a title is metadata for the person watching, so a session that ends
/// because a terminal refused an escape sequence has traded something that
/// matters for something that does not.
pub trait TerminalTitle: Send + Sync {
    /// Announces the model now serving the session.
    ///
    /// Implementations own the framing and the escaping. A model id is a
    /// configured string, and a configured string is not an escape sequence
    /// until whoever writes it to a terminal makes it one.
    fn set_model(&self, model: &ModelId);

    /// Restores whatever the terminal called itself before.
    fn clear(&self);
}

/// A title setter for hosts with no title to set.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalTitle;

impl TerminalTitle for NoTerminalTitle {
    fn set_model(&self, _model: &ModelId) {}

    fn clear(&self) {}
}

#[cfg(test)]
mod tests;
