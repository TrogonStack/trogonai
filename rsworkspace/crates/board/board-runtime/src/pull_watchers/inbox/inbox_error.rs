#[derive(Debug, thiserror::Error)]
pub enum InboxError {
    #[error("an inbox batch contains between 1 and 50 events")]
    BatchSize,
    #[error("an inbox event ID contains between 1 and 300 characters")]
    EventId,
    #[error("inbox locations must belong to their sync key")]
    Location,
    #[error("an inbox event must agree with its channel and thread")]
    Envelope,
    #[error("inbox raw payload is not valid JSON")]
    RawJson(#[source] serde_json::Error),
    #[error("an inbox limit is between 1 and 50")]
    Limit,
    #[error("an inbox history limit is between 1 and 500")]
    HistoryLimit,
    #[error("inbox lease entropy unavailable")]
    Entropy(#[source] getrandom::Error),
}
