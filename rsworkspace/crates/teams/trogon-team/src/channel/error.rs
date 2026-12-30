/// A rejected channel command or an event that could not follow prior history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChannelError {
    #[error("incomplete channel scope")]
    InvalidScope,
    #[error("channel scope differs from the stream")]
    WrongStream,
    #[error("channel has not been created")]
    MissingChannel,
    #[error("channel already exists")]
    AlreadyCreated,
    #[error("channel is archived")]
    Archived,
    #[error("invalid channel successor")]
    InvalidSuccessor,
    #[error("missing or empty principal")]
    InvalidPrincipal,
    #[error("principal is already a channel member")]
    AlreadyMember,
    #[error("principal is not a channel member")]
    NotMember,
    #[error("missing or empty message id")]
    InvalidMessageId,
    #[error("message id is already recorded")]
    DuplicateMessageId,
    #[error("missing or empty idempotency key")]
    InvalidIdempotencyKey,
    #[error("idempotent post already accepted")]
    AlreadyAccepted,
    #[error("idempotency key reused with a different post")]
    IdempotencyConflict,
    #[error("missing or empty sealed payload reference")]
    InvalidPayloadRef,
    #[error("reply targets an unknown or invisible message")]
    InvalidReply,
    #[error("mentions must name distinct current members within the channel limit")]
    InvalidMention,
    #[error("reader cursor is outside the visible range")]
    InvalidCursor,
    #[error("channel replay budget exhausted")]
    HistoryLimit,
    #[error("channel revision changed")]
    StaleRevision,
    #[error("invalid channel revision")]
    InvalidRevision,
    #[error("missing channel event")]
    MissingEvent,
    #[error("invalid channel snapshot")]
    InvalidSnapshot,
    #[error("channel event payload could not be decoded")]
    CorruptPayload,
}
