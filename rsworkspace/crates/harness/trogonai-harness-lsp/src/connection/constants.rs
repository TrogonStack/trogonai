use std::time::Duration;

/// How often a wait with nothing to signal it looks at its deadline and cancel token.
pub(super) const POLL: Duration = Duration::from_millis(5);

/// How long a notification, an answer to the server, or a cancellation may take to write.
pub(super) const SHORT_WRITE: Duration = Duration::from_secs(1);

/// How long the server is given to finish what it was saying when it is shut down.
pub(super) const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// The server questions answered with `null`: registrations this client never
/// acts on, progress tokens it never displays, and refresh requests whose only
/// effect would be to ask again, which the next wait does anyway.
pub(super) const NULL_ANSWERED: &[&str] = &[
    "client/registerCapability",
    "client/unregisterCapability",
    "window/workDoneProgress/create",
    "window/showMessageRequest",
    "window/showDocument",
    "workspace/diagnostic/refresh",
    "workspace/semanticTokens/refresh",
    "workspace/inlayHint/refresh",
    "workspace/inlineValue/refresh",
    "workspace/codeLens/refresh",
    "workspace/foldingRange/refresh",
];
