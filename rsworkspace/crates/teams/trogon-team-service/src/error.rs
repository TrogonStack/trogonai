use trogon_team::TeamError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TeamServiceError {
    #[error("team access denied")]
    Denied,
    #[error("invalid team request")]
    InvalidInput,
    #[error("agent unavailable for membership")]
    AgentUnavailable,
    #[error("team does not exist")]
    NotFound,
    #[error("team revision changed")]
    Conflict,
    #[error("team service dependency unavailable")]
    Unavailable,
    #[error("invalid team history")]
    InvalidHistory,
    #[error("team history exceeds the replay limit")]
    HistoryLimit,
    #[error(transparent)]
    Membership(#[from] TeamError),
}
