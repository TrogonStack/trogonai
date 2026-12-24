//! Kept beside the orchestration logic so `trogonai-harness-agent` does not depend on
//! `trogonai-harness-render`, which keeps the agent usable while the renderer crate is
//! still landing sibling transcript modules.

pub use crate::app_lifecycle::constants::{
    ABNORMAL_EXIT_RESTORE_SEQUENCE, ALTERNATE_MOUSE_TRACKING_ENTER_SEQUENCE, ALTERNATE_MOUSE_TRACKING_LEAVE_SEQUENCE,
    ALTERNATE_SCREEN_ENTER_SEQUENCE, ALTERNATE_SCREEN_LEAVE_SEQUENCE, TERMINAL_TAKEOVER_RESET_SEQUENCE,
    TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE,
};
use crate::app_lifecycle::constants::{INTERACTIVE_MODE_ENABLE_SEQUENCE, TMUX_INTERACTIVE_MODE_ENABLE_SEQUENCE};

/// Everything to send to leave the alternate screen, giving back mouse reporting
/// when a screen had turned it on.
#[must_use]
pub const fn alternate_screen_leave_sequence(mouse_tracking_active: bool) -> &'static str {
    if mouse_tracking_active {
        concat!("\x1b[?1000l\x1b[?1006l", "\x1b[?1049l")
    } else {
        ALTERNATE_SCREEN_LEAVE_SEQUENCE
    }
}

/// Everything to send to put this terminal into interactive mode.
#[must_use]
pub const fn interactive_mode_enable_sequence(tmux: Option<&str>) -> &'static str {
    if tmux.is_none() {
        INTERACTIVE_MODE_ENABLE_SEQUENCE
    } else {
        TMUX_INTERACTIVE_MODE_ENABLE_SEQUENCE
    }
}

/// Everything to send when an externally-terminated runtime must restore the
/// terminal before dying.
#[must_use]
pub const fn abnormal_exit_restore_sequence(tmux: Option<&str>) -> &'static str {
    if tmux.is_none() {
        ABNORMAL_EXIT_RESTORE_SEQUENCE
    } else {
        TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE
    }
}

/// Everything to send when leaving interactive mode on a clean shutdown.
#[must_use]
pub const fn normal_exit_restore_sequence(tmux: Option<&str>) -> &'static str {
    if tmux.is_none() {
        "\x1b[?2031l\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[4l\x1b[?6l\x1b[?2004l\x1b[<u\x1b[>4;0m"
    } else {
        "\x1b[?2031l\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[4l\x1b[?6l\x1b[?2004l\x1b[>4;0m"
    }
}

/// The sequence that puts the cursor at `row` and `col`, both counted from one.
#[must_use]
pub fn move_cursor_sequence(row: u16, col: u16) -> String {
    format!("\x1b[{row};{col}H")
}
