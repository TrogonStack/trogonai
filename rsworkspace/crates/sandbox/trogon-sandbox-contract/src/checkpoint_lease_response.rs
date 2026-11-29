use crate::{CheckpointId, LeaseError};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum CheckpointLeaseResponse {
    Checkpointed { checkpoint_id: CheckpointId },
    Denied(LeaseError),
}
