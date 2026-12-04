use trogon_sandbox_contract::{DriveError, LeaseError};

use super::AuthDenialReason;

/// A request refused by the authorization gate.
#[derive(Debug, PartialEq, Eq)]
pub struct Unauthorized {
    pub reason: AuthDenialReason,
}

impl From<Unauthorized> for LeaseError {
    fn from(denied: Unauthorized) -> Self {
        match denied.reason {
            AuthDenialReason::Backend(_) => Self::Backend {
                message: "authorization backend unavailable".to_owned(),
            },
            reason => Self::Unauthorized {
                reason: format!("{reason:?}"),
            },
        }
    }
}

impl From<Unauthorized> for DriveError {
    fn from(denied: Unauthorized) -> Self {
        match denied.reason {
            AuthDenialReason::Backend(_) => Self::StorageBackend {
                message: "authorization backend unavailable".to_owned(),
            },
            reason => Self::Unauthorized {
                reason: format!("{reason:?}"),
            },
        }
    }
}
