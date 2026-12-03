use serde::{Deserialize, Serialize};

use crate::{LeaseError, LeaseId, OperationId};

/// Outcome of a [`DeleteLeaseRequest`](crate::DeleteLeaseRequest), tagged by `outcome`.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum DeleteLeaseResponse {
    Deleted {
        /// The durable operation that carried the delete, when the broker recorded one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<OperationId>,
    },
    Denied(LeaseError),
}

/// Delete wire reply. Only a successful managed workspace delete confirms the exact lease ID.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeleteLeaseReply {
    #[serde(flatten)]
    pub response: DeleteLeaseResponse,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_lease_id: Option<LeaseId>,
}
