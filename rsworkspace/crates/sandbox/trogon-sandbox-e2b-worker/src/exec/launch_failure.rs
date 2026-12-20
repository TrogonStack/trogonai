use trogon_sandbox_contract::LeaseError;

/// Why a launch failed, and whether anything of it can still be in the guest.
#[derive(Debug)]
pub(super) enum LaunchFailure {
    /// The launcher was refused, or what it started was stopped and removed. It can never run.
    NothingLeft(LeaseError),
    Unproven(LeaseError),
}

impl From<LaunchFailure> for LeaseError {
    fn from(failure: LaunchFailure) -> Self {
        match failure {
            LaunchFailure::NothingLeft(error) | LaunchFailure::Unproven(error) => error,
        }
    }
}
