use crate::Hypervisor;
use std::collections::HashMap;
use trogon_sandbox_contract::CheckpointId;

/// Kept under one lease lock. Retiring the guest drops all of its checkpoints.
pub(crate) struct LeaseGuest<H: Hypervisor> {
    pub(crate) guest: H::Guest,
    pub(crate) checkpoints: HashMap<CheckpointId, H::Checkpoint>,
}
