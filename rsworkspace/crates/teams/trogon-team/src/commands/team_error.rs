/// A rejected command or an event that could not follow the preceding history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TeamError {
    /// A tenant, project or team identifier is missing or empty.
    #[error("incomplete team scope")]
    InvalidScope,
    /// A command or event names another tenant, project or team.
    #[error("team scope differs from the stream")]
    WrongStream,
    /// The command requires an existing team.
    #[error("team has not been created")]
    MissingTeam,
    /// A team can only be created once.
    #[error("team already exists")]
    AlreadyCreated,
    /// A member must reference an Agent.
    #[error("missing agent identifier")]
    InvalidMember,
    /// An Agent can only appear once in the membership.
    #[error("agent is already a member")]
    AlreadyMember,
    /// A removal requires current membership.
    #[error("agent is not a member")]
    NotMember,
    /// A writer used an obsolete team revision.
    #[error("team revision changed")]
    StaleRevision,
    /// A revision is absent, skipped, repeated or exhausted.
    #[error("invalid team revision")]
    InvalidRevision,
    /// Further additions would consume history reserved for removals.
    #[error("team membership additions exhausted")]
    HistoryLimit,
    /// The event has no recognized case.
    #[error("missing team event")]
    MissingEvent,
    /// The state could not result from the membership transitions.
    #[error("invalid team snapshot")]
    InvalidSnapshot,
}
