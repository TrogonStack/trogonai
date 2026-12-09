use std::num::NonZeroU32;

use crate::InstaboxProviderError;
use crate::constants::SIZES;

/// The InstaBox machine size a lease request is fitted to.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct MachineSize {
    pub(crate) vcpus: u32,
    pub(crate) mem_mib: u32,
}

impl MachineSize {
    /// Picks the smallest InstaBox size that is no smaller than the request, so a lease never runs on less
    /// than it asked for. A request larger than every offered size is refused.
    pub(crate) fn fit(vcpu_millis: Option<u32>, memory_mib: NonZeroU32) -> Result<Self, InstaboxProviderError> {
        let wanted_cpu = vcpu_millis.map_or(1, |millis| millis.div_ceil(1000).max(1));
        let wanted_memory = memory_mib.get();
        SIZES
            .into_iter()
            .find(|(vcpus, mem_mib)| *vcpus >= wanted_cpu && *mem_mib >= wanted_memory)
            .map(|(vcpus, mem_mib)| Self { vcpus, mem_mib })
            .ok_or(InstaboxProviderError::Rejected(
                "the requested machine size is unavailable on InstaBox",
            ))
    }
}
