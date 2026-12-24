//! Terminal mode sequences and measured-size layout construction.
//!
//! Derived row geometry lives in [`trogonai_harness_types::Layout`], beside the row and column
//! dimensions that define it. This module owns terminal byte sequences and converts a measured size
//! into that layout.

use trogonai_harness_host::terminal_window::{TerminalStream, TerminalWindow, TerminalWindowError};
use trogonai_harness_types::{Layout, TerminalTooSmallError};

mod constants;
use constants::TMUX_INTERACTIVE_MODE_ENABLE_SEQUENCE;
pub use constants::{
    ABNORMAL_EXIT_RESTORE_SEQUENCE, ALTERNATE_MOUSE_TRACKING_ENTER_SEQUENCE, ALTERNATE_MOUSE_TRACKING_LEAVE_SEQUENCE,
    ALTERNATE_SCREEN_ENTER_SEQUENCE, ALTERNATE_SCREEN_LEAVE_SEQUENCE, INTERACTIVE_MODE_ENABLE_SEQUENCE,
    NORMAL_EXIT_RESTORE_SEQUENCE, PROGRAM_STATUS_CLEAR_SEQUENCE, TERMINAL_TAKEOVER_RESET_SEQUENCE,
    THEME_BACKGROUND_QUERY, THEME_BACKGROUND_QUERY_WITH_FENCE, THEME_COLOR_SCHEME_QUERY,
    THEME_NOTIFICATION_ENABLE_SEQUENCE, THEME_RESPONSE_FENCE_QUERY, TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE,
    TMUX_NORMAL_EXIT_RESTORE_SEQUENCE,
};

/// Everything to send when leaving interactive mode on a clean shutdown.
#[must_use]
pub const fn normal_exit_restore_sequence(tmux: Option<&str>) -> &'static str {
    if tmux.is_none() {
        NORMAL_EXIT_RESTORE_SEQUENCE
    } else {
        TMUX_NORMAL_EXIT_RESTORE_SEQUENCE
    }
}

/// Everything to send when an externally-terminated trogonai must restore the
/// terminal before dying.
#[must_use]
pub const fn abnormal_exit_restore_sequence(tmux: Option<&str>) -> &'static str {
    if tmux.is_none() {
        ABNORMAL_EXIT_RESTORE_SEQUENCE
    } else {
        TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE
    }
}

/// Everything to send to leave the alternate screen, giving back mouse
/// reporting too when a screen had turned it on.
#[must_use]
pub const fn alternate_screen_leave_sequence(mouse_tracking_active: bool) -> &'static str {
    if mouse_tracking_active {
        concat!("\x1b[?1000l\x1b[?1006l", "\x1b[?1049l")
    } else {
        ALTERNATE_SCREEN_LEAVE_SEQUENCE
    }
}

/// The same, with the cursor left hidden.
///
/// The trailing `\x1b[?25l` is what tells the two apart: this is the sequence for leaving a full-screen view and repainting the ordinary frame underneath, where showing the cursor before the repaint would flash it in whatever position the screen being torn down had left it.
#[must_use]
pub const fn alternate_screen_frame_restore_sequence(mouse_tracking_active: bool) -> &'static str {
    if mouse_tracking_active {
        concat!("\x1b[?1000l\x1b[?1006l", "\x1b[?1049l", "\x1b[?25l")
    } else {
        concat!("\x1b[?1049l", "\x1b[?25l")
    }
}

/// Everything to send to put this terminal into interactive mode.
///
/// `Option<&str>` keeps that exactly, because tmux passes the kitty keyboard request through without understanding it, and a terminal on the far side of that would answer trogonai with a report tmux never told it to expect.
#[must_use]
pub const fn interactive_mode_enable_sequence(tmux: Option<&str>) -> &'static str {
    if tmux.is_none() {
        INTERACTIVE_MODE_ENABLE_SEQUENCE
    } else {
        TMUX_INTERACTIVE_MODE_ENABLE_SEQUENCE
    }
}

/// Why a terminal has no usable layout right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum LayoutError {
    /// The terminal would not say how large it is.
    #[error("UnableToReadTerminalSize")]
    UnableToReadTerminalSize,
    /// The terminal has no room for the frame trogonai draws.
    #[error("TerminalTooSmallError")]
    TerminalTooSmallError,
}

impl From<TerminalTooSmallError> for LayoutError {
    fn from(_: TerminalTooSmallError) -> Self {
        Self::TerminalTooSmallError
    }
}

impl From<TerminalWindowError> for LayoutError {
    fn from(_: TerminalWindowError) -> Self {
        Self::UnableToReadTerminalSize
    }
}

/// Measures the terminal and works out where the frame's rows sit.
///
/// # Errors
///
/// Returns [`LayoutError::UnableToReadTerminalSize`] when the terminal
/// would not say how large it is, and [`LayoutError::TerminalTooSmallError`]
/// when it has no room for the frame.
pub fn query_layout(
    window: &dyn TerminalWindow,
    stream: TerminalStream,
    footer_rows: u16,
) -> Result<Layout, LayoutError> {
    Ok(window.size(stream)?.layout(footer_rows)?)
}

/// The sequence that puts the cursor at `row` and `col`, both counted from
/// one.
#[must_use]
pub fn move_cursor_sequence(row: u16, col: u16) -> String {
    format!("\x1b[{row};{col}H")
}

#[cfg(test)]
mod tests;
