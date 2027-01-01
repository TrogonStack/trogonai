use serde::{Deserialize, Serialize};

/// Why a device operation failed after it was admitted, tagged by `kind`.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum DeviceError {
    #[error("another principal holds device control")]
    ControlHeld,
    #[error("device operation sequence is out of order")]
    OutOfOrder,
    /// The element reference is not in the latest snapshot.
    #[error("element reference is unknown")]
    UnknownElement,
    #[error("device operation is invalid")]
    InvalidOperation,
    #[error("device is unavailable")]
    Unavailable,
    #[error("application was not found")]
    AppNotFound,
}
