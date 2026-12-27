//! Admission for a lease whose proxy must serve Agent Vault runtime bindings.

use trogon_sandbox_contract::{ProviderCapabilityProfile, ProviderKind, SandboxSpec, VaultBinding};

use crate::vault_binding_unsupported_error::VaultBindingUnsupportedError;

/// Refuses a lease that asks for a vault binding on a path where no egress proxy can substitute it. `why` says what
/// the path lacks.
pub fn refuse_vault_binding(
    provider: ProviderKind,
    binding: Option<&VaultBinding>,
    why: &'static str,
) -> Result<(), VaultBindingUnsupportedError> {
    if binding.is_some() {
        return Err(VaultBindingUnsupportedError::new(provider, why));
    }
    Ok(())
}

/// Refuses a lease that asks for a vault binding on a worker whose profile does not advertise secret substitution,
/// which is what the binding needs from the egress proxy. Every worker's `lease` calls this with its own profile
/// before provisioning, next to [`reject_unsupported_privileged`](crate::reject_unsupported_privileged).
pub fn reject_unsupported_vault_binding(
    spec: &SandboxSpec,
    profile: &ProviderCapabilityProfile,
) -> Result<(), VaultBindingUnsupportedError> {
    if !profile.isolation.supports_secret_substitution.is_supported() {
        refuse_vault_binding(
            profile.provider,
            spec.vault_binding(),
            "the worker does not advertise secret substitution, so no egress proxy can substitute the sentinel",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
