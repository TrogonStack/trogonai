//! Constants for the `session_journal_selection` module.

use std::time::Duration;

/// The variable that turns the journal on and names where it is kept.
pub(super) const VARIABLE: &str = "TROGONAI_AGENT_JOURNAL";

/// The value that keeps the journal in NATS JetStream.
pub(super) const NATS: &str = "nats";

/// The variable that names the JetStream stream.
pub(super) const STREAM: &str = "TROGONAI_AGENT_JOURNAL_STREAM";

/// The variable that names the stream's subject prefix.
pub(super) const SUBJECTS: &str = "TROGONAI_AGENT_JOURNAL_SUBJECTS";

/// The stream used when none is named.
pub(super) const DEFAULT_STREAM: &str = "TROGONAI_AGENT_JOURNALS";

/// The subject prefix used when none is named.
pub(super) const DEFAULT_SUBJECTS: &str = "trogonai.agent.journals";

/// How long the launch waits to reach NATS, and then again to open the
/// journal stream.
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
