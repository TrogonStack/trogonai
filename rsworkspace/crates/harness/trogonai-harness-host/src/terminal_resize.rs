//! Noticing that this process's own terminal changed size.
//!
//! `supports_resize_signal` is a `comptime` switch over `builtin.os.tag`
//! that makes both install and uninstall no-ops where the signal does not
//! exist. Here that is [`TerminalResizeError::Unsupported`] from an
//! implementation that has no signal to offer, rather than a `cfg`, because
//! a `cfg` is what the host seam exists to avoid.

/// Why resize notifications could not be arranged.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalResizeError {
    /// This host does not notify anyone when its terminal changes size.
    #[error("this host does not report terminal resizes")]
    Unsupported,
    /// Arranging the notification itself failed.
    #[error("terminal resizes could not be watched: {0}")]
    Failed(String),
}

/// Arranges to be told when this process's own terminal changes size.
pub trait TerminalResize {
    /// Starts watching for resizes, until the returned watch is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalResizeError::Unsupported`] on a host with no
    /// resize notification, and [`TerminalResizeError::Failed`] when
    /// arranging it failed.
    fn watch(&self) -> Result<Box<dyn TerminalResizes>, TerminalResizeError>;
}

/// A live resize watch, read by polling rather than interrupting.
pub trait TerminalResizes {
    /// Whether the terminal has changed size since this was last asked,
    /// clearing the notice so the next ask reports only what came after.
    fn take_resized(&mut self) -> bool;
}

/// A resize seam for hosts that never change size.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalResize;

impl TerminalResize for NoTerminalResize {
    fn watch(&self) -> Result<Box<dyn TerminalResizes>, TerminalResizeError> {
        Err(TerminalResizeError::Unsupported)
    }
}

/// A resize watch that can be told a resize happened, without a signal.
#[cfg(feature = "memory")]
#[derive(Debug, Clone, Default)]
pub struct ScriptedTerminalResize;

/// A resize watch a test raises resizes on by hand.
#[cfg(feature = "memory")]
#[derive(Debug, Clone, Copy, Default)]
pub struct ScriptedTerminalResizes {
    pending: bool,
}

#[cfg(feature = "memory")]
impl ScriptedTerminalResizes {
    /// Raises one terminal resize notification.
    pub const fn raise(&mut self) {
        self.pending = true;
    }
}

#[cfg(feature = "memory")]
impl TerminalResizes for ScriptedTerminalResizes {
    fn take_resized(&mut self) -> bool {
        core::mem::replace(&mut self.pending, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_that_never_changes_size_says_so_rather_than_reporting_no_resizes_forever() {
        assert!(matches!(
            NoTerminalResize.watch().err(),
            Some(TerminalResizeError::Unsupported)
        ));
    }

    #[cfg(feature = "memory")]
    #[test]
    fn one_raised_resize_is_reported_once_and_then_is_gone() {
        let mut resizes = ScriptedTerminalResizes::default();
        assert!(!resizes.take_resized());
        resizes.raise();
        assert!(resizes.take_resized());
        assert!(!resizes.take_resized());
    }
}
