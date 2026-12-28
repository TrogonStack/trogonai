/// Rejected input command or event that cannot follow the preceding history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    #[error("incomplete input scope")]
    InvalidScope,
    #[error("input scope differs from the stream")]
    WrongStream,
    #[error("missing or empty input identifier")]
    InvalidId,
    #[error("input has not been requested")]
    MissingInput,
    #[error("input was already requested")]
    AlreadyRequested,
    #[error("input is already terminal")]
    AlreadyTerminal,
    #[error("caller does not own this input request")]
    WrongCaller,
    #[error("attachment does not match the live request")]
    WrongAttachment,
    #[error("person is not authorized for this answer")]
    UnauthorizedPerson,
    #[error("offer or result conflicts with a prior decision")]
    Conflict,
    #[error("input revision changed")]
    StaleRevision,
    #[error("invalid input revision")]
    InvalidRevision,
    #[error("expiry must be after the supplied clock and within the bound")]
    InvalidExpiry,
    #[error("input request has expired")]
    Expired,
    #[error("identical command was already applied")]
    Idempotent,
    #[error("missing input event")]
    MissingEvent,
    #[error("invalid input snapshot")]
    InvalidSnapshot,
    #[error("input history limit reached")]
    HistoryLimit,
}
