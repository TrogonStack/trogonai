/// Whether a service may run without a dispatch signing key.
///
/// Parsed once from the operator's explicit opt-in; the default is [`Refused`](Self::Refused).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsignedDispatch {
    /// A missing signing key stops the service from starting.
    Refused,
    /// The operator opted in: a missing signing key leaves dispatches unsigned.
    Allowed,
}

impl From<bool> for UnsignedDispatch {
    fn from(allowed: bool) -> Self {
        if allowed { Self::Allowed } else { Self::Refused }
    }
}
