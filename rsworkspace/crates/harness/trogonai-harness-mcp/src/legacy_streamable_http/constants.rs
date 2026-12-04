use super::Version;

/// How many events one bounded stream may deliver before the runtime stops reading.
pub const MAX_SSE_EVENTS: usize = 1024;

/// How long the closing `DELETE` is given to retire a session.
pub const CLOSE_TIMEOUT_MS: i64 = 250;

/// Every revision the runtime accepts on this transport, newest first.
pub const SUPPORTED_VERSIONS: [Version; 4] = [
    Version::V20251125,
    Version::V20250618,
    Version::V20250326,
    Version::V20241105,
];

/// The revision the runtime asks for when it has a choice.
pub const PREFERRED_VERSION: Version = SUPPORTED_VERSIONS[0];

/// How long a cancellation nobody is waiting on is given to reach the server.
pub(super) const CANCELLATION_TIMEOUT_MS: i64 = 100;

/// The scope legacy transport messages are traced under.
pub(super) const TRACE_SCOPE: &str = "mcp";
