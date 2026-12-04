use crate::LostBackend;

/// What a restarted worker found when it looked for the backend resource of a ready attempt.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Adoption {
    /// The resource is there and the worker serves the lease again.
    Adopted,
    /// The worker cannot serve the lease; the broker is told to end it.
    Lost(LostBackend),
}
