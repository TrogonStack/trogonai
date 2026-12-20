use trogon_sandbox_contract::LeaseError;

/// Why a command launch failed, and whether anything of it can still run its command.
#[derive(Debug)]
pub enum LaunchFailure {
    /// Nothing was started, or what was started is gone. The command can never run.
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
