/// The guest's diagnostic for a stream ID failure, command rejection or fault.
///
/// The ordered details preserve causes that crossed the WIT boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestCommandDiagnostic {
    /// Stable, machine-readable command error code the guest reported.
    pub code: String,
    /// Human-readable description of the failure.
    pub message: String,
    /// Ordered key/value pairs carrying the error's source chain, most specific cause last.
    pub details: Vec<(String, String)>,
}

impl std::fmt::Display for GuestCommandDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl From<trogon_decider_wit::host::CommandDiagnostic> for GuestCommandDiagnostic {
    fn from(value: trogon_decider_wit::host::CommandDiagnostic) -> Self {
        Self {
            code: value.code,
            message: value.diagnostic.message,
            details: value.diagnostic.details,
        }
    }
}
