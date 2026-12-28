/// Failures from reading or deciding handoff operator control.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    /// The expected revision no longer matches, or a concurrent writer won.
    #[error("handoff control conflict")]
    Conflict,
    /// The command or identifiers are not admissible for this handoff.
    #[error("invalid handoff control command")]
    Invalid,
    /// The control history could not be opened, read or appended.
    #[error("handoff control unavailable")]
    Unavailable,
}
