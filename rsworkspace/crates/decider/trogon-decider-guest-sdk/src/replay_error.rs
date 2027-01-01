use crate::ErrorDetails;

/// Failure applying a recorded event. A proposed event fails through the decision instead.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// A stored event belonging to the decider could not be decoded.
    #[error("failed to decode event: {0}")]
    DecodeFailed(#[source] Box<dyn std::error::Error>),
    /// The decoded event violates a transition invariant.
    #[error("failed to evolve state: {0}")]
    InvalidTransition(#[source] Box<dyn std::error::Error>),
}

impl ReplayError {
    /// Render only at the wire boundary, preserving the chain of sources.
    pub fn diagnostic(&self) -> ErrorDetails {
        ErrorDetails::from_error(self)
    }
}
