use trogon_sandbox_wasm_machine::MachineError;

use super::capture_id::InvalidCaptureIdError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum CaptureError {
    #[error(transparent)]
    InvalidId(#[from] InvalidCaptureIdError),
    #[error("capture requires a completed guest filesystem flush")]
    GuestNotSynced,
    #[error("cold disk capture is not configured")]
    Unavailable,
    #[error("disk capture failed: {0}")]
    Machine(#[from] MachineError),
    #[error("capture storage failed: {0}")]
    Storage(#[from] std::io::Error),
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RefusalReason {
    InvalidRequest,
    Unavailable,
    CaptureFailed,
    StorageFailed,
}

impl From<&CaptureError> for RefusalReason {
    fn from(error: &CaptureError) -> Self {
        match error {
            CaptureError::InvalidId(_) | CaptureError::GuestNotSynced => Self::InvalidRequest,
            CaptureError::Unavailable => Self::Unavailable,
            CaptureError::Machine(_) => Self::CaptureFailed,
            CaptureError::Storage(_) => Self::StorageFailed,
        }
    }
}
