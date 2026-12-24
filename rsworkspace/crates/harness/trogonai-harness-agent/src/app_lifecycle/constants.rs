/// Turns on X10 and SGR extended mouse reporting for alternate screens.
pub const ALTERNATE_MOUSE_TRACKING_ENTER_SEQUENCE: &str = "\x1b[?1000h\x1b[?1006h";

/// Turns off X10 and SGR extended mouse reporting.
pub const ALTERNATE_MOUSE_TRACKING_LEAVE_SEQUENCE: &str = "\x1b[?1000l\x1b[?1006l";

/// Switches to the alternate screen buffer.
pub const ALTERNATE_SCREEN_ENTER_SEQUENCE: &str = "\x1b[?1049h";

/// Leaves the alternate screen buffer.
pub const ALTERNATE_SCREEN_LEAVE_SEQUENCE: &str = "\x1b[?1049l";

/// Resets terminal modes before a terminal-session screen takes over.
pub const TERMINAL_TAKEOVER_RESET_SEQUENCE: &str = "\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[?2004l\x1b[<u\x1b[>4;0m\x1b[4l\x1b[?6l\x1b[?7h\x1b[0m\x1b[?25h";

/// Puts a terminal the runtime is talking to directly into interactive mode.
pub(crate) const INTERACTIVE_MODE_ENABLE_SEQUENCE: &str = "\x1b[>4;2m\x1b[>1u\x1b[?2004h\x1b[?7l";

/// The same, minus the kitty keyboard request, for a terminal reached through tmux.
pub(crate) const TMUX_INTERACTIVE_MODE_ENABLE_SEQUENCE: &str = "\x1b[>4;2m\x1b[?2004h\x1b[?7l";

/// Full abnormal-exit restoration for a terminal the runtime talks to directly.
pub const ABNORMAL_EXIT_RESTORE_SEQUENCE: &str = "\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[?1049l\x1b[?7h\x1b[4l\x1b[?6l\x1b[0m\x1b[?25h\x1b[?2031l\x1b[?2004l\x1b[<u\x1b[>4;0m\n";

/// Abnormal-exit restoration when the runtime runs inside tmux.
pub const TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE: &str = "\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[?1049l\x1b[?7h\x1b[4l\x1b[?6l\x1b[0m\x1b[?25h\x1b[?2031l\x1b[?2004l\x1b[>4;0m\n";
