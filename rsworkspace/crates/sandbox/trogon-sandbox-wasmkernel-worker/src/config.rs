use std::num::NonZeroU32;
use std::path::PathBuf;

use trogon_sandbox_contract::WorkerId;

use crate::{HostProgram, TemplateName};

/// What the operator sets for a wasmkernel worker.
#[derive(Debug, Clone)]
pub struct WasmkernelConfig {
    /// The image a lease names to get this worker's sandbox.
    pub template: TemplateName,
    pub host: HostProgram,
    /// The worker's own folder: its ledger, and the folders of its leases.
    pub state_dir: PathBuf,
    pub max_leases: NonZeroU32,
    pub worker_id: Option<WorkerId>,
}
