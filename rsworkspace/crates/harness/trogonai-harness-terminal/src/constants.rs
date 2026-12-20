use crate::lifecycle::Action;
use crate::render::RenderCell;
use std::num::NonZeroU64;
use std::time::Duration;
use trogonai_harness_host::Mode;

/// How long a client waits, in total, to reach a host that is already up.
pub(crate) const CONNECT_DEADLINE: Duration = Duration::from_secs(10);

/// How long a client waits, once connected, for the host's own greeting.
pub(crate) const HANDSHAKE_DEADLINE: Duration = Duration::from_millis(5_000);

/// How long between attempts at an authority lock somebody else holds.
pub(crate) const AUTHORITY_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// How long a client waits for the host's answer to a request already sent,
/// once connected and greeted.
///
/// This stands in for "no deadline" without overflowing the arithmetic
/// [`trogonai_harness_host::PrivateConnection::receive_exact`] does internally on a real
/// deadline far enough in the future.
pub(crate) const RESPONSE_WAIT: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 100);

/// The longest `host::await_test_failure_release` holds an injected failure.
/// Longer than any test waits before it creates the release file.
pub(crate) const TEST_FAILURE_HOLD_LIMIT: Duration = Duration::from_secs(30);

/// As many exchanges as a client will carry on at once.
pub(crate) const MAX_ACTIVE_REQUESTS: usize = 32;

pub(crate) const MAX_PENDING: usize = 32;

/// How many bytes a frame's header is.
pub const HEADER_LEN: usize = 28;

/// The four bytes every frame of this protocol begins with.
pub(crate) const MAGIC: [u8; 4] = *b"TGTH";

/// The actions in the order the wire numbers them.
pub(crate) const ACTIONS: [Action; 10] = [
    Action::Start,
    Action::Read,
    Action::Screen,
    Action::Write,
    Action::Wait,
    Action::Inspect,
    Action::List,
    Action::Resize,
    Action::Signal,
    Action::Close,
];

/// The argument that puts a launched copy of the runtime into terminal-host mode.
pub const INTERNAL_MODE: &str = "--trogonai-internal-terminal-host";

/// The socket file's name within the host directory.
pub const ENDPOINT_NAME: &str = "host.sock";

/// The advisory lock file's name within the host directory.
pub const LOCK_NAME: &str = "host.lock";

pub(crate) const IDENTITY_NAME: &str = "host.json";

pub(crate) const HOST_DIR_NAME: &str = "terminal-host";

pub(crate) const DEFAULT_IDLE_GRACE_MS: u64 = 30_000;

pub(crate) const IDENTITY_MAX_BYTES: usize = 1024;

pub(crate) const TRANSPORT_HASH_BYTES: usize = 16;

pub(crate) const TRANSPORT_HASH_CONTEXT: &[u8] = b"trogonai.terminal.transport.v3\0";

/// How many requests one connection holds active at once.
pub(crate) const MAX_CONNECTION_REQUESTS: usize = 32;

/// The endpoint file's permissions once bound: owner read and write only.
///
/// [`verify_endpoint_permissions`] checks an accepted socket against this same mode.
pub(crate) const SOCKET_PERMISSIONS: Mode = Mode::PRIVATE_FILE;

/// How many descriptors this host wants to be allowed to hold at once.
///
/// Every live session costs a pty, a control pipe and a connection, so the ceiling a shell
/// hands its children is not enough for a host serving several at once.
pub(crate) const DESIRED_FILE_DESCRIPTOR_LIMIT: u64 = 1024;

/// How long a write to a client connection may block before giving up.
pub(crate) const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long one poll of the listening socket waits for a connection.
pub(crate) const LISTENER_POLL_MS: u64 = 50;

/// How often the accept loop polls its listener between checks of whether
/// the host has decided to stop.
///
/// The wait duration itself is [`LISTENER_POLL_MS`], carried over unchanged from
/// `listenerReady`'s own poll call.
pub(crate) const ACCEPT_POLL: Duration = Duration::from_millis(LISTENER_POLL_MS);

/// How often this host checks that the process that started each native
/// terminal is still there.
pub(crate) const OWNER_POLL: Duration = Duration::from_millis(100);

/// The next message off `io`, or `None` once the peer is gone or this host
/// has decided to stop.
pub(crate) const HOST_READ_WAIT: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 100);

/// How many requests a host will hold before it turns one away.
pub const QUEUE_CAPACITY: usize = 16;

/// How many exchanges a host will owe an answer to at once.
pub const OUTCOME_CAPACITY: usize = 32;

/// The longest a piece of text carried inside terminal authority may be.
pub const MAX_AUTHORITY_TEXT_BYTES: usize = 4096;

/// The longest a command may be.
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;

/// The longest a shell's path may be.
pub const MAX_SHELL_PATH_BYTES: usize = 4096;

/// The most bytes one write may carry.
pub const MAX_WRITE_BYTES: usize = 64 * 1024;

/// The most keys or control characters one write may carry.
pub const MAX_WRITE_ITEMS: usize = 4096;

/// The longest a pattern to match against may be.
pub const MAX_MATCH_BYTES: usize = 4096;

/// The most monitors one session may carry.
pub const MAX_MONITOR_DEFINITIONS: usize = 32;

/// The most sessions one listing may name.
pub const MAX_LIST_RESULTS: usize = 256;

/// The longest the text of one rendered cell may be.
pub const MAX_CELL_TEXT_BYTES: usize = 64;

/// The largest a rendered screen may be.
pub const MAX_RENDER_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

/// The largest a saved screen may be.
pub const MAX_CHECKPOINT_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// The largest one frame from a terminal host may be.
pub const MAX_HOST_FRAME_BYTES: usize = 1024 * 1024;

/// The most rows or columns a terminal may have.
pub const MAX_DIMENSION: u16 = 4096;

/// The scope a skipped refresh is recorded under.
#[expect(dead_code, reason = "Retained for terminal lifecycle integration.")]
pub(crate) const TRACE_SCOPE: &str = "terminal";

/// What the registry is told a run that ran out of time failed with.
pub(crate) const TIMEOUT_EXPIRED: &str = "TimeoutExpired";

/// The longest a wait that is only asking what already happened may take.
pub(crate) const IMMEDIATE_WAIT_CEILING_MS: NonZeroU64 = NonZeroU64::new(1).expect("one is not zero");

/// How much of an ended session's filed output one read takes.
pub(crate) const ENDED_OWNER_READ_BYTES: usize = 64 * 1024;

/// The byte that says the output is repainting a screen rather than adding to it.
pub(crate) const ESCAPE: u8 = 0x1b;

/// How many times minting will ask for entropy before giving up.
///
/// A source that only ever answers zeroes is broken rather than unlucky, and waiting forever is
/// not how a broken source should read.
pub(crate) const PROOF_ATTEMPTS: usize = 8;

/// The revision this build speaks.
pub const CURRENT_PROTOCOL_REVISION: u16 = 5;

/// The revision before it, which this build still understands.
pub const PREVIOUS_PROTOCOL_REVISION: u16 = 4;

/// The oldest revision a greeting may claim.
pub const OLDEST_HELLO_REVISION: u16 = 1;

/// The revision a greeting falls back to when a peer is older than the last.
pub const COMPATIBILITY_HELLO_REVISION: u16 = PREVIOUS_PROTOCOL_REVISION - 1;

/// The most cells a screen may have, before their text is counted.
pub const MAX_RENDER_CELLS: usize = MAX_RENDER_SNAPSHOT_BYTES / std::mem::size_of::<RenderCell>();
