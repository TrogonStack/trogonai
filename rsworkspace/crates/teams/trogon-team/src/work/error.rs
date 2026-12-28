/// Rejected work command or event that cannot follow the preceding history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WorkError {
    #[error("incomplete work scope")]
    InvalidScope,
    #[error("work scope differs from the stream")]
    WrongStream,
    #[error("missing or empty work identifier")]
    InvalidId,
    #[error("fencing token must be positive")]
    InvalidFence,
    #[error("work has not been offered")]
    MissingWork,
    #[error("work was already offered")]
    AlreadyOffered,
    #[error("work is already terminal")]
    AlreadyTerminal,
    #[error("work is not claimed")]
    NotClaimed,
    #[error("another caller still holds a live claim")]
    ClaimHeld,
    #[error("caller does not hold the live claim")]
    WrongCaller,
    #[error("role is not authorized for this work")]
    WrongRole,
    #[error("required capabilities are missing")]
    MissingCapability,
    #[error("requested budget exceeds capacity or the offer")]
    BudgetExceeded,
    #[error("offer or result conflicts with a prior decision")]
    Conflict,
    #[error("work revision changed")]
    StaleRevision,
    #[error("invalid work revision")]
    InvalidRevision,
    #[error("fencing token is stale")]
    StaleFence,
    #[error("claim has expired")]
    ClaimExpired,
    #[error("expiry must be after the supplied clock")]
    InvalidExpiry,
    #[error("identical offer or result was already applied")]
    Idempotent,
    #[error("missing work event")]
    MissingEvent,
    #[error("invalid work snapshot")]
    InvalidSnapshot,
    #[error("work history limit reached")]
    HistoryLimit,
}
