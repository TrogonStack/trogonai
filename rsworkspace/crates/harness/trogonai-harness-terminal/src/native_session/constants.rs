use crate::cursor::RawCursor;
use std::time::Duration;

/// The argument that selects the launcher subcommand: `<program> <LAUNCHER_MODE>`, nothing
/// else.
pub(crate) const LAUNCHER_MODE: &str = "--trogonai-internal-terminal-launcher";

/// The argument that selects the control-marker subcommand: `<program> <CONTROL_MODE>
/// <control-socket-path> <nonce> <event>`.
pub(crate) const CONTROL_MODE: &str = "--trogonai-internal-terminal-control";

/// The most native pty sessions this host may run at once.
pub(crate) const MAX_SESSIONS: usize = 16;

/// The most bytes read from a pty in one chunk.
pub(crate) const MAX_READ_BYTES: usize = 64 * 1024;

/// The most bytes a [`LauncherConfig`] may serialize to.
pub const MAX_LAUNCHER_CONFIG_BYTES: usize = crate::limits::MAX_COMMAND_BYTES * 6
    + crate::limits::MAX_AUTHORITY_TEXT_BYTES * 2
    + crate::limits::MAX_SHELL_PATH_BYTES * 2
    + 4096;

/// How often a busy-wait loop that waits on the launcher watchdog re-checks
/// its condition, in nanoseconds.
pub(crate) const WAIT_POLL_NS: u64 = 5 * 1_000_000;

/// How long a graceful close waits before it gives up, in milliseconds.
pub(crate) const GRACEFUL_CLOSE_MS: i64 = 800;

/// How often the launcher's control loop polls its socket, in milliseconds.
pub(crate) const CONTROL_POLL_MS: i32 = 50;

/// How long the control loop waits for a marker frame to arrive completely
/// once a connection is accepted, in milliseconds.
pub(crate) const MARKER_FRAME_TIMEOUT_MS: i64 = 5_000;

/// How long the runtime waits for a marker acknowledgement before deciding the peer
/// is gone.
pub(crate) const MARKER_ACK_TIMEOUT_MS: i64 = crate::tmux_session::MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS;

/// The byte the launcher watchdog reads on its stdin to release a queued
/// command.
///
/// Distinct from `trogonai-harness-host`'s `foreground_session::RELEASE_BYTE`: that is a
/// different protocol on a different transport.
pub(crate) const COMMAND_RELEASE_BYTE: u8 = 2;

/// The length, in bytes, of the nonce a launched shell authenticates with.
pub(crate) const CONTROL_NONCE_LEN: usize = 32;

/// The length, in bytes, of one marker frame: the nonce plus its kind byte.
pub(crate) const MARKER_FRAME_LEN: usize = CONTROL_NONCE_LEN + 1;

/// The size a native pty starts at when nothing else requests one.
pub(crate) const DEFAULT_DIMENSIONS: crate::render::Dimensions = match crate::render::Dimensions::new(24, 80) {
    Ok(dimensions) => dimensions,
    Err(_) => panic!("24x80 is always a valid terminal size"),
};

/// How many bytes one [`ControlFrame`] takes on the wire: a kind byte plus a
/// little-endian `u32`.
pub(crate) const CONTROL_FRAME_LEN: usize = 5;

pub(crate) const WAIT_POLL: Duration = Duration::from_nanos(super::WAIT_POLL_NS);

pub(crate) const INITIAL_CURSOR: RawCursor = RawCursor::new(std::num::NonZeroU64::MIN, 0);

/// A well-formed, 32-lowercase-hex-digit backend identity: what
/// `Paths::init` requires, and what the scripted capture handshake hands
/// back from `receive_exact(32, _)`.
///
/// All zeros because a caller building a matching [`DurableSession`] with
/// `FixedEntropy::zeroed()` (as `recover_tmux.rs`'s own `a_durable_session`
/// test helper does) gets exactly this value for `Record::backend_identity`
/// (`DurableSession::create`, `store/durable_session.rs`: 16 zero bytes,
/// hex-encoded). A caller must reuse that same zeroed entropy so the
/// recovered session's own `backend_identity` agrees with this fixture's
/// scripted manifest, paths and process replies.
pub(crate) const IDENTITY: &str = "00000000000000000000000000000000";

pub(crate) const PANE_ID: &str = "%1";

pub(crate) const PANE_PID: &str = "4242";

pub(crate) const PANE_PROCESS_TOKEN: &str = "linux:0123456789abcdef0123456789abcdef:1";

/// The `durable_root` every scripted reply and seeded file in this fixture
/// agrees with: [`super::super::registry::test_seams`]'s own value, so a
/// caller building a [`super::super::registry::RegistrySeams`] on top of
/// that fixture needs no override to make this fixture's paths agree with
/// it.
pub(crate) const DURABLE_ROOT: &str = "/durable";

/// The `transport_root` counterpart to [`DURABLE_ROOT`], also
/// [`super::super::registry::test_seams`]'s own value.
pub(crate) const TRANSPORT_ROOT: &str = "/transport";
