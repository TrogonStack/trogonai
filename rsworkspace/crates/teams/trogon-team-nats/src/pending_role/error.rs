/// Failures from reading or mutating the pending private-role request queue.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PendingRoleError {
    /// The expected revision no longer matches, a concurrent writer won, or the
    /// same key was reused with different durable terms.
    #[error("pending role request conflict")]
    Conflict,
    /// The command, identifiers, or timing are not admissible.
    #[error("invalid pending role request")]
    Invalid,
    /// Protected history could not be decoded or evolved safely.
    #[error("pending role history is invalid")]
    InvalidHistory,
    /// Protected history exceeds the bounded replay limit.
    #[error("pending role history exceeds the replay limit")]
    HistoryLimit,
    /// Project enumeration found more keys than the caller bound.
    #[error("pending role listing exceeds the caller bound")]
    Overflow,
    /// The queue could not be opened, read or appended.
    #[error("pending role queue unavailable")]
    Unavailable,
}
