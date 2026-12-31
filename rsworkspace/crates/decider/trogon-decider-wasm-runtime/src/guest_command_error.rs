/// A guest-reported command error from stream ID resolution or a decision.
///
/// The ordered details preserve causes that crossed the WIT boundary.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct GuestCommandError {
    /// Stable, machine-readable command error code the guest reported.
    pub code: String,
    /// Human-readable description of the failure.
    pub message: String,
    /// Ordered key/value pairs carrying the error's source chain, most specific cause last.
    pub details: Vec<(String, String)>,
}

impl From<trogon_decider_wit::host::CommandError> for GuestCommandError {
    fn from(value: trogon_decider_wit::host::CommandError) -> Self {
        Self {
            code: value.code,
            message: value.diagnostic.message,
            details: value.diagnostic.details,
        }
    }
}
