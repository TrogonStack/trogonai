use serde::{Deserialize, Serialize};

use crate::{GuestPreviewResponse, LeaseError};

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum PreviewHttpResult {
    Completed(GuestPreviewResponse),
    PortNotExposed,
    Unsupported,
    TooLarge,
    Unavailable,
    Denied(LeaseError),
}
