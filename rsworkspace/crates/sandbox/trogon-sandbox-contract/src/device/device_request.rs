use crate::{DeviceOp, LeaseId};
use serde::{Deserialize, Serialize};

/// A request to operate on the device held by one lease.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceRequest {
    pub lease_id: LeaseId,
    #[serde(flatten)]
    pub op: DeviceOp,
}
