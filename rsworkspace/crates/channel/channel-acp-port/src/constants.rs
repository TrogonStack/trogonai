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
/// [`INBOUND_ACK_WAIT`], so several heartbeats can be lost before a live turn
/// is redelivered.
pub(crate) const INBOUND_PROGRESS_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(INBOUND_ACK_WAIT.as_secs() / 10);

/// Deliveries before JetStream gives up on a message that keeps failing.
pub(crate) const INBOUND_MAX_DELIVER: i64 = 5;

/// Closes a partial reply whose turn failed. The turn is retried, so the full
/// answer follows in new messages below.
pub(crate) const REPLY_INTERRUPTED: &str = "\n\n(interrupted; answering again)";

/// Closes a partial reply whose turn a `/new` stopped.
pub(crate) const REPLY_STOPPED: &str = "\n\n(stopped)";
