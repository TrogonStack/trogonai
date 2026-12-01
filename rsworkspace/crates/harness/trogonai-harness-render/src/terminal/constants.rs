/// Puts a terminal trogonai is talking to directly into interactive mode.
///
/// Turns on modify-other-keys level 2 (`\x1b[>4;2m`), the kitty keyboard
/// protocol's disambiguate-escape-codes flag (`\x1b[>1u`), bracketed paste
/// (`\x1b[?2004h`), and turns off autowrap (`\x1b[?7l`).
pub const INTERACTIVE_MODE_ENABLE_SEQUENCE: &str = "\x1b[>4;2m\x1b[>1u\x1b[?2004h\x1b[?7l";

/// The same, minus the kitty keyboard request, for a terminal reached through tmux.
pub(super) const TMUX_INTERACTIVE_MODE_ENABLE_SEQUENCE: &str = "\x1b[>4;2m\x1b[?2004h\x1b[?7l";

/// Asks the terminal to report on its own when its theme changes.
pub const THEME_NOTIFICATION_ENABLE_SEQUENCE: &str = "\x1b[?2031h";

/// Asks whether the terminal's color scheme is light or dark.
pub const THEME_COLOR_SCHEME_QUERY: &str = "\x1b[?996n";

/// Asks the terminal for its background color as an OSC 11 reply.
pub const THEME_BACKGROUND_QUERY: &str = "\x1b]11;?\x1b\\";

/// A primary device attributes request, which every terminal answers.
///
/// Sent after a query a terminal may not understand, so that an answer to
/// this one marks the end of whatever the terminal was going to say.
pub const THEME_RESPONSE_FENCE_QUERY: &str = "\x1b[c";

/// The background query with a fence behind it, so a terminal that ignores
/// the query still ends the exchange.
pub const THEME_BACKGROUND_QUERY_WITH_FENCE: &str = "\x1b]11;?\x1b\\\x1b[c";

/// Leaves the alternate screen, putting back whatever was on the terminal
/// before trogonai switched to it.
pub const ALTERNATE_SCREEN_LEAVE_SEQUENCE: &str = "\x1b[?1049l";

/// Turns off X10 mouse reporting and SGR extended mouse reporting.
pub const ALTERNATE_MOUSE_TRACKING_LEAVE_SEQUENCE: &str = "\x1b[?1000l\x1b[?1006l";

/// Turns on X10 mouse reporting and SGR extended mouse reporting for an
/// alternate-screen view.
pub const ALTERNATE_MOUSE_TRACKING_ENTER_SEQUENCE: &str = "\x1b[?1000h\x1b[?1006h";

/// Switches to the alternate screen buffer.
pub const ALTERNATE_SCREEN_ENTER_SEQUENCE: &str = "\x1b[?1049h";

/// Resets terminal modes before a terminal-session screen takes over.
pub const TERMINAL_TAKEOVER_RESET_SEQUENCE: &str = "\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[?2004l\x1b[<u\x1b[>4;0m\x1b[4l\x1b[?6l\x1b[?7h\x1b[0m\x1b[?25h";

/// Removes the native UI record without clearing the root or sibling records.
pub const PROGRAM_STATUS_CLEAR_SEQUENCE: &str = "\x1b]7501;state=clear:id=trogonai\x1b\\";

/// Full abnormal-exit restoration for a terminal trogonai talks to directly.
pub const ABNORMAL_EXIT_RESTORE_SEQUENCE: &str = "\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[?1049l\x1b[?7h\x1b[4l\x1b[?6l\x1b[0m\x1b[?25h\x1b[?2031l\x1b[?2004l\x1b]7501;state=clear:id=trogonai\x1b\\\x1b[<u\x1b[>4;0m\n";

/// Abnormal-exit restoration when trogonai runs inside tmux.
pub const TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE: &str = "\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[?1049l\x1b[?7h\x1b[4l\x1b[?6l\x1b[0m\x1b[?25h\x1b[?2031l\x1b[?2004l\x1b]7501;state=clear:id=trogonai\x1b\\\x1b[>4;0m\n";

/// Normal shutdown restoration for a terminal trogonai talks to directly.
pub const NORMAL_EXIT_RESTORE_SEQUENCE: &str = "\x1b[?2031l\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[4l\x1b[?6l\x1b[?2004l\x1b]7501;state=clear:id=trogonai\x1b\\\x1b[<u\x1b[>4;0m";

/// Normal shutdown restoration when trogonai runs inside tmux.
pub const TMUX_NORMAL_EXIT_RESTORE_SEQUENCE: &str = "\x1b[?2031l\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1004l\x1b[?1006l\x1b[?1l\x1b>\x1b[4l\x1b[?6l\x1b[?2004l\x1b]7501;state=clear:id=trogonai\x1b\\\x1b[>4;0m";
