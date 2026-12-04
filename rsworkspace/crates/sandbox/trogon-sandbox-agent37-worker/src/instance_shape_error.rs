use crate::constants::{MAX_MEMORY_MIB, MAX_VCPU_MILLIS};

/// A requested size no Agent37 default-type instance offers.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum InstanceShapeError {
    #[error("{0} MiB of memory exceeds the {MAX_MEMORY_MIB} MiB Agent37 offers")]
    Memory(u32),
    #[error("{0} millis of vCPU exceeds the {MAX_VCPU_MILLIS} Agent37 offers")]
    Cpu(u32),
}
