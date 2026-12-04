/// The argument that selects the launcher subcommand:
/// `<program> <LAUNCHER_MODE> <backend-identity>`.
pub const LAUNCHER_MODE: &str = "--trogonai-internal-terminal-tmux-launcher";

/// The argument that selects the screen-capture subcommand:
/// `<program> <CAPTURE_MODE> <socket-path> <backend-identity>`.
pub const CAPTURE_MODE: &str = "--trogonai-internal-terminal-tmux-capture";

/// The tmux session option the runtime marks its owned sessions with.
pub(crate) const NAMESPACE_OPTION: &str = "@trogonai_terminal_namespace";

/// The value [`NAMESPACE_OPTION`] is set to on a session the runtime owns.
pub(crate) const NAMESPACE_VALUE: &str = "1";

/// The oldest tmux major version the runtime's backend supports.
pub(crate) const MINIMUM_TMUX_MAJOR: u16 = 3;

/// The oldest tmux minor version the runtime's backend supports, at
/// [`MINIMUM_TMUX_MAJOR`].
pub(crate) const MINIMUM_TMUX_MINOR: u16 = 2;

/// The most output the runtime reads back from one `tmux` invocation.
pub(crate) const MAX_COMMAND_OUTPUT_BYTES: usize = 64 * 1024;

/// The most bytes a [`LauncherConfig`] may serialize to.
pub(crate) const MAX_LAUNCHER_CONFIG_BYTES: usize = crate::limits::MAX_COMMAND_BYTES * 6
    + crate::limits::MAX_AUTHORITY_TEXT_BYTES * 3
    + crate::limits::MAX_SHELL_PATH_BYTES * 2
    + 8192;

/// The most bytes a lifecycle history may grow to: 8 frames of
/// [`LIFECYCLE_FRAME_BYTES`] each.
pub(crate) const MAX_LIFECYCLE_BYTES: usize = 8 * 5;

/// The length, in bytes, of the nonce a launched shell authenticates with.
pub(crate) const CONTROL_NONCE_LEN: usize = 32;

/// The length, in bytes, of one marker frame: the nonce plus its kind byte.
pub(crate) const MARKER_FRAME_LEN: usize = CONTROL_NONCE_LEN + 1;

/// How often a poll loop that waits on a marker or a signal file checks
/// again.
pub(crate) const POLL_NS: u64 = 5 * 1_000_000;

/// How long cleanup waits for an owned session to settle before giving up.
pub(crate) const CLEANUP_SETTLE_DEADLINE_MS: i64 = 500;

/// How long a screen capture request waits to be accepted.
pub(crate) const CAPTURE_ACCEPT_DEADLINE_MS: i64 = 2_000;

/// How long the runtime waits for a marker acknowledgement before deciding the peer
/// is gone.
pub const MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS: i64 = 15_000;

/// The margin subtracted from [`MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS`] so a
/// deadline derived from it expires before the acknowledgement itself would
/// have timed out.
pub(crate) const MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS: i64 = 1_000;

/// How long the launcher waits for the shell to report itself ready.
pub(crate) const MARKER_SHELL_START_DEADLINE_MS: i64 = 60_000;

/// How long the launcher waits for a command to start once the shell is
/// ready.
pub(crate) const MARKER_COMMAND_ARRIVAL_DEADLINE_MS: i64 =
    MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS - MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS;

/// How long the launcher waits for the next connected marker frame.
pub(crate) const MARKER_CONNECTED_FRAME_DEADLINE_MS: i64 =
    MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS - MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS;

/// How long the launcher waits to be released to run a queued command.
pub(crate) const COMMAND_RELEASE_DEADLINE_MS: i64 =
    MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS - MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS;

/// How often a deadline-bounded wait loop re-checks its condition.
pub(crate) const DEADLINE_POLL_MS: i64 = 50;

/// How long [`Backend::wait_for_prepared`] waits for the launcher to report
/// itself prepared.
pub(crate) const WAIT_FOR_PREPARED_DEADLINE_MS: i64 = 2_000;

/// The environment variable a test may set to shorten a peer deadline.
///
/// Never lengthens one: [`PeerDeadline::init`] clamps whatever it reads to the
/// caller's own default.
pub(crate) const TEST_DEADLINE_OVERRIDE_VAR: &str = "TROGONAI_AGENT_TERMINAL_TEST_TMUX_DEADLINE_MS";

/// The number of bytes one frame occupies: a one-byte kind and a
/// little-endian `u32` value.
pub(crate) const LIFECYCLE_FRAME_BYTES: usize = 5;

/// The environment variable a test may set to make
/// [`cleanup_owned_namespace_with_evidence`] fail right before it would kill
/// the tmux session, without actually running `tmux`.
pub(crate) const FAIL_TMUX_CLOSE_CLEANUP_VAR: &str = "TROGONAI_AGENT_TERMINAL_TEST_FAIL_TMUX_CLOSE_CLEANUP";

/// The `tmux display-message -p` format string [`parse_pane`] expects its
/// input to have been produced by.
pub(crate) const PANE_STATUS_FORMAT: &str = "#{session_name}|#{window_name}|#{pane_id}|#{pane_pid}|#{pane_dead}|#{pane_dead_status}|#{pane_width}|#{pane_height}|#{cursor_y}|#{cursor_x}|#{cursor_flag}|#{cursor_shape}|#{cursor_blinking}|#{alternate_on}|#{origin_flag}|#{wrap_flag}|#{insert_flag}|#{mouse_standard_flag}|#{mouse_button_flag}|#{mouse_any_flag}|#{keypad_cursor_flag}|#{keypad_flag}";

/// The window name a pane the runtime owns is always started under.
pub(crate) const OWNED_WINDOW_NAME: &str = "terminal";

/// The most a `pipe-pane`-piped write is read into, and relayed, at once.
pub(crate) const CAPTURE_BUFFER_BYTES: usize = 64 * 1024;
