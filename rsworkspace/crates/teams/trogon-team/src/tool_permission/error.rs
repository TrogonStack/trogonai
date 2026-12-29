/// Rejected tool-permission command or event that cannot follow the preceding history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ToolPermissionError {
    #[error("incomplete tool permission scope")]
    InvalidScope,
    #[error("tool permission scope differs from the stream")]
    WrongStream,
    #[error("missing or empty tool permission identifier")]
    InvalidId,
    #[error("tool permission has not been requested")]
    MissingPermission,
    #[error("tool permission was already requested")]
    AlreadyRequested,
    #[error("tool permission is already terminal")]
    AlreadyTerminal,
    #[error("caller does not own this tool permission request")]
    WrongCaller,
    #[error("attachment does not match the live request")]
    WrongAttachment,
    #[error("authenticated agent does not match the scoped agent")]
    WrongAgent,
    #[error("person is not authorized for this decision")]
    UnauthorizedPerson,
    #[error("offer or result conflicts with a prior decision")]
    Conflict,
    #[error("tool permission revision changed")]
    StaleRevision,
    #[error("invalid tool permission revision")]
    InvalidRevision,
    #[error("expiry must be after the supplied clock and within the bound")]
    InvalidExpiry,
    #[error("tool permission request has expired")]
    Expired,
    #[error("identical command was already applied")]
    Idempotent,
    #[error("missing tool permission event")]
    MissingEvent,
    #[error("invalid tool permission snapshot")]
    InvalidSnapshot,
    #[error("tool permission history limit reached")]
    HistoryLimit,
    #[error("approval is required before consume")]
    NotApproved,
}
