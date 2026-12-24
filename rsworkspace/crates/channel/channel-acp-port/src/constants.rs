/// What the bridge says back when a command has nothing else to do. A reset
/// with no follow-up prompt produces no agent output, so without this the user
/// gets silence.
pub const NEW_SESSION_ACKNOWLEDGEMENT: &str = "Started a new session.";

/// How long the inbound consumer waits for an ack before redelivering. Long
/// enough that a bridge which stopped heartbeating (crashed, partitioned) is
/// presumed dead rather than slow; the heartbeat keeps live turns from ever
/// reaching it.
pub(crate) const INBOUND_ACK_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// How often a pending inbound message is marked in progress. A tenth of
/// `INBOUND_ACK_WAIT`, so several heartbeats can be lost before a live turn is
/// redelivered.
pub const INBOUND_PROGRESS_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(INBOUND_ACK_WAIT.as_secs() / 10);

/// Deliveries before JetStream gives up on a message that keeps failing.
pub(crate) const INBOUND_MAX_DELIVER: i64 = 5;

/// Closes a partial reply whose turn failed. The turn is retried, so the full
/// answer follows in new messages below.
pub(crate) const REPLY_INTERRUPTED: &str = "\n\n(interrupted; answering again)";

/// Closes a partial reply whose turn a `/new` stopped.
pub(crate) const REPLY_STOPPED: &str = "\n\n(stopped)";

/// Closes a partial reply whose turn ended without writing the rest: a session
/// was lost part way and the fresh one answered nothing.
pub(crate) const REPLY_UNANSWERED: &str = "\n\n(ended without an answer)";

/// How long a dead letter is kept. Long enough for someone to notice, look and
/// replay after a weekend or a holiday; it is not an archive.
pub(crate) const DEAD_LETTER_RETENTION: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);

/// How long to wait for the dead-letter stream to confirm it stored a copy
/// before giving up on it, so a stalled server cannot hold the chat's lane.
pub(crate) const DEAD_LETTER_STORE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The header naming the stream a dead letter came from.
pub const HEADER_SOURCE_STREAM: &str = "Trogon-Dead-Letter-Stream";

/// The subject it was published to there, which names its platform and kind.
pub const HEADER_SOURCE_SUBJECT: &str = "Trogon-Dead-Letter-Subject";
/// Its sequence in that stream, which is what a replay fetches it by while the
/// stream still retains it.
pub const HEADER_SOURCE_SEQUENCE: &str = "Trogon-Dead-Letter-Sequence";
/// How many deliveries it took before the bridge gave up.
pub const HEADER_DELIVERIES: &str = "Trogon-Dead-Letter-Deliveries";
/// The failure of the last delivery, with its causes, on one line.
pub const HEADER_ERROR: &str = "Trogon-Dead-Letter-Error";

/// The first wait before asking an unavailable agent to initialize again.
pub(crate) const INITIALIZE_BACKOFF_START: std::time::Duration = std::time::Duration::from_secs(1);

/// The longest wait between asks, so an agent that comes back is found within
/// half a minute however long it was gone.
pub(crate) const INITIALIZE_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(30);

/// How many turns a bridge runs at once unless configured: enough for a team's
/// chats to be answered side by side, few enough that one agent is not handed
/// a crowd.
pub(crate) const DEFAULT_MAX_CONCURRENT_TURNS: std::num::NonZeroUsize = std::num::NonZeroUsize::MIN.saturating_add(15);

/// How long a thread's conversation is kept once it goes quiet, unless
/// configured: a week, long enough to pick an exchange back up after a
/// weekend.
pub(crate) const DEFAULT_THREAD_IDLE_HOURS: std::num::NonZeroU64 = std::num::NonZeroU64::MIN.saturating_add(7 * 24 - 1);

/// Starts the line that tells a user what the agent is doing while it works
/// through a tool, before the tool's own title.
pub(crate) const TOOL_RUNNING_PREFIX: &str = "Working: ";

/// The reply to a turn that acted through tools without writing anything, so
/// the chat shows it finished rather than nothing at all.
pub const TOOLS_ONLY_REPLY: &str = "Done.";

/// The reply to a turn that acted only through tools and had one fail, which
/// must not read as success.
pub const TOOLS_FAILED_REPLY: &str = "Finished, but a step failed.";

/// The longest a tool title is shown, in characters, before it is cut.
pub(crate) const TOOL_TITLE_MAX_CHARS: usize = 80;

/// How long a turn waits for more of its album after the last part of it came.
/// A platform sends the parts back to back, each a delivery of its own.
pub(crate) const ALBUM_QUIET: std::time::Duration = std::time::Duration::from_secs(1);

/// Where the agent's host keeps the `channel-media-mcp` binary.
pub(crate) const ENV_MEDIA_COMMAND: &str = "CHANNEL_MEDIA_MCP_COMMAND";
