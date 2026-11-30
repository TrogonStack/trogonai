use std::num::NonZeroU32;

use crate::InstanceShapeError;
use crate::constants::{MAX_MEMORY_MIB, MAX_VCPU_MILLIS};

const SHAPES: [(u32, u32); 4] = [(2, 4), (4, 8), (4, 16), (4, 32)];

/// An instance shape Agent37 offers on its default type: vCPUs and memory in GB.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct InstanceShape {
    cpu: u32,
    memory_gb: u32,
}

impl InstanceShape {
    pub fn cpu(self) -> u32 {
        self.cpu
    }

    pub fn memory_gb(self) -> u32 {
        self.memory_gb
    }

    /// The smallest shape that is no smaller than the request. A request Agent37 cannot size is refused rather
    /// than clamped, so an instance is never smaller than asked for.
    pub fn fit(vcpu_millis: Option<u32>, memory_mib: NonZeroU32) -> Result<Self, InstanceShapeError> {
        let memory_mib = memory_mib.get();
        if memory_mib > MAX_MEMORY_MIB {
            return Err(InstanceShapeError::Memory(memory_mib));
        }
        let wanted_cpu = match vcpu_millis {
            Some(millis) if millis > MAX_VCPU_MILLIS => return Err(InstanceShapeError::Cpu(millis)),
            Some(millis) => millis.div_ceil(1000).max(1),
            None => 1,
        };
        let wanted_gb = memory_mib.div_ceil(1024);
        SHAPES
            .into_iter()
            .find(|(cpu, memory)| *cpu >= wanted_cpu && *memory >= wanted_gb)
            .map(|(cpu, memory_gb)| Self { cpu, memory_gb })
            .ok_or(InstanceShapeError::Memory(memory_mib))
    }
}
