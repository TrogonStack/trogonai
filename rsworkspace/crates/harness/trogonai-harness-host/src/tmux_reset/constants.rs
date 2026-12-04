use std::time::Duration;

/// Names the tmux server a pane belongs to.
pub(super) const TMUX_ENV: &str = "TMUX";

/// Names the pane the reset applies to.
pub(super) const TMUX_PANE_ENV: &str = "TMUX_PANE";

/// Clears attributes and scrolls a fresh screen into view before the reset
/// proper repaints it.
pub(super) const TMUX_RESET_SEQUENCE: &[u8] = b"\x1b[0m\x1b[3J\x1b[2J\x1b[H";

/// How many times the pane is polled for having gone blank.
pub(super) const SCREEN_CLEAR_ATTEMPTS: u32 = 5;

/// How long to wait between polls.
pub(super) const SCREEN_CLEAR_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Clears the pane's history unless it is showing a tmux mode.
///
/// `clear-history` also dismisses copy mode and the session chooser, and
/// `choose-tree` zooming a split pane is itself what triggers a resize reset.
/// The decision is made inside the tmux server, in the same command, so a
/// mode entered between a separate query and the clear cannot be dismissed.
/// `-C` runs tmux commands rather than a shell, so only tmux's own
/// `pane_id` enters the command text.
pub(super) const MODE_SAFE_HISTORY_CLEAR: &str = "#{?pane_in_mode,,clear-history -t #{pane_id}}";
