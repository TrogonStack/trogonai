use trogon_sandbox_contract::{ProviderCapabilityProfile, SandboxSpec};

use crate::resource_unsupported_error::ResourceUnsupportedError;
use crate::sized_resource::SizedResource;

/// Rejects a spec whose machine size falls outside the ranges `profile.resources` advertises.
///
/// A `vcpu_millis` or `disk_mib` the spec sets must lie in the advertised range, and a worker that
/// advertises none for it cannot honor any value. Every spec carries a `memory_mib`, so memory is
/// checked only against a worker that advertises a memory range. The broker places leases by the
/// same ranges; this is the check the worker makes again where the lease would run, so a request
/// that reaches it another way is not run at a size it cannot hold. A worker calls this with the
/// profile it advertises, next to [`reject_unsupported_privileged`](crate::reject_unsupported_privileged).
pub fn reject_unsupported_resources(
    spec: &SandboxSpec,
    profile: &ProviderCapabilityProfile,
) -> Result<(), ResourceUnsupportedError> {
    let resources = &profile.resources;
    let asked = [
        (SizedResource::VcpuMillis, spec.vcpu_millis(), resources.vcpu_millis),
        (SizedResource::DiskMib, spec.disk_mib(), resources.disk_mib),
        (
            SizedResource::MemoryMib,
            resources.memory_mib.map(|_| spec.memory_mib().get()),
            resources.memory_mib,
        ),
    ];
    for (resource, requested, advertised) in asked {
        if let Some(requested) = requested
            && !advertised.is_some_and(|range| range.contains(requested))
        {
            return Err(ResourceUnsupportedError::new(resource, requested, advertised));
        }
    }
    Ok(())
}
