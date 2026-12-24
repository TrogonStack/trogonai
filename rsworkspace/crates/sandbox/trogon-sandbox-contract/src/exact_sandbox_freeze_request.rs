use serde::{Deserialize, Serialize};

use crate::{LeaseId, SandboxId};

/// Identifies both the routed lease and the native sandbox for pause recovery.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExactSandboxFreezeRequest {
    pub lease_id: LeaseId,
    pub sandbox_id: SandboxId,
}
