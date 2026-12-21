//! Messages the interactive entry point prints when it refuses to start.

pub(super) const NOT_A_TERMINAL: &str = "trogonai-agent requires an interactive terminal (TTY).\n";
pub(super) const TERMINAL_TOO_SMALL: &str = "trogonai-agent needs at least 5 terminal rows.\n";
pub(super) const RECORDING_START_FAILED: &str = "trogonai-agent: unable to start terminal recording.\n";
pub(super) const NO_SAVED_SESSIONS: &str = "trogonai-agent: no saved sessions for this workspace.\n";
pub(super) const SESSION_NOT_FOUND: &str = "trogonai-agent: saved session not found.\n";
pub(super) const SESSION_BUSY: &str = "trogonai-agent: another Trogonai process may be using this session (running or suspended); check other terminals or run jobs, then use fg or quit that process\n";
pub(super) const SESSION_LOCK_UNSUPPORTED: &str =
    "trogonai-agent: the filesystem cannot provide the required session lock\n";
pub(super) const SESSION_UPDATING: &str = "trogonai-agent: this session is being updated; wait a moment and retry\n";
pub(super) const ONE_OFF_NOT_RESUMABLE: &str = "trogonai-agent: one-off child sessions cannot accept additional prompts; create a persistent child to continue the conversation\n";
pub(super) const INVALID_SESSION: &str = "trogonai-agent: saved session is unreadable. Run `trogonai-agent doctor`; if it is recoverable, use `trogonai-agent session recover <id>`.\n";
pub(super) const UNSUPPORTED_SESSION: &str =
    "trogonai-agent: saved session uses an unsupported version and cannot be resumed by this trogonai build.\n";
pub(super) const MISSING_RELAUNCH_HANDOFF: &str = "trogonai-agent: upgrade installed, but no validated resume handoff was available. Your conversation remains on disk; run `trogonai-agent doctor`.\n";
