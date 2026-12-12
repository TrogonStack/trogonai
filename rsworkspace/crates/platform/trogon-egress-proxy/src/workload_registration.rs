use std::time::SystemTime;

use trogon_workload_identity::{IdentityConfig, RegistrationSet};
pub use trogon_workload_registration::RegistrationProjectionError;
use trogon_workload_registration::decode_registration_snapshot;

/// Accepts a live registration snapshot for this proxy's own tenant, project, trust domain and recovery fence.
pub fn decode_registration(
    payload: &[u8],
    config: &IdentityConfig,
    now: SystemTime,
) -> Result<RegistrationSet, RegistrationProjectionError> {
    let local = config.local();
    decode_registration_snapshot(
        payload,
        local.tenant(),
        local.project(),
        local.spiffe_id().trust_domain().as_str(),
        config.recovery_fence(),
        now,
    )
}

#[cfg(test)]
mod tests;
