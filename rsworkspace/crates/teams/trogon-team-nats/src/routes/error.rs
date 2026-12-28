/// Failures from reading or setting Team direct-message routing policy.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    /// The expected revision no longer matches, a concurrent writer won, or a
    /// `request_id` was reused with different command fields.
    #[error("team route conflict")]
    Conflict,
    /// The command or identifiers are not admissible.
    #[error("invalid team route command")]
    InvalidInput,
    /// Protected history could not be decoded or evolved safely.
    #[error("team route history is invalid")]
    InvalidHistory,
    /// Protected history exceeds the bounded replay limit.
    #[error("team route history exceeds the replay limit")]
    HistoryLimit,
    /// The route history could not be opened, read or appended.
    #[error("team route unavailable")]
    Unavailable,
}
