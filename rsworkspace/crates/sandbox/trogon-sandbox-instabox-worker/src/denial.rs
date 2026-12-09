use trogon_sandbox_contract::{LeaseError, LeaseId};

use crate::InstaboxProviderError;

pub(crate) fn denial(lease: &LeaseId, error: &InstaboxProviderError) -> LeaseError {
    match error {
        InstaboxProviderError::NotHeld => LeaseError::LeaseNotFound {
            lease_id: lease.clone(),
        },
        InstaboxProviderError::Rejected(reason) => LeaseError::InvalidSpec {
            reason: (*reason).to_owned(),
        },
        other => LeaseError::Backend {
            message: other.to_string(),
        },
    }
}
