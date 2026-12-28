use serde::Serialize;
use trogon_sandbox_contract::LeaseError;

/// The answer to a verb the worker does not serve. Both forms are part of the reply type of every verb they are used
/// for.
#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum Refusal {
    Unsupported,
    Denied(LeaseError),
}

impl Refusal {
    pub(crate) fn invalid(reason: impl Into<String>) -> Self {
        Self::Denied(LeaseError::InvalidSpec { reason: reason.into() })
    }
}
