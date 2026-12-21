//! The reserved lease environment keys that ask for an Agent Vault runtime binding.
//!
//! A lease opts into runtime bindings with two keys of its spec environment. A worker whose command path cannot have
//! the egress proxy substitute a sentinel for the real secret must refuse the lease, never run it without the binding;
//! [`refuse_vault_binding`] is the one check they share.

use std::collections::BTreeMap;

use trogon_sandbox_contract::{ProviderCapabilityProfile, ProviderKind, SandboxSpec};

use crate::vault_binding_unsupported_error::VaultBindingUnsupportedError;

/// The lease spec environment key naming the Agent Vault session the lease serves.
pub const VAULT_SESSION_ID_ENV: &str = "TROGON_VAULT_SESSION_ID";
/// The lease spec environment key listing, comma-separated, the domain patterns a bound value may be substituted at.
pub const VAULT_INJECT_HOSTS_ENV: &str = "TROGON_VAULT_INJECT_HOSTS";

/// Whether `name` is one of the two reserved vault keys.
pub fn is_vault_binding_key(name: &str) -> bool {
    name == VAULT_SESSION_ID_ENV || name == VAULT_INJECT_HOSTS_ENV
}

/// Whether the lease environment names either reserved vault key, even with an empty value.
pub fn requests_vault_binding(env: &BTreeMap<String, String>) -> bool {
    env.keys().any(|name| is_vault_binding_key(name))
}

/// Refuses a lease that asks for a vault binding on a path where no egress proxy can substitute it. `why` says what
/// the path lacks.
pub fn refuse_vault_binding(
    provider: ProviderKind,
    env: &BTreeMap<String, String>,
    why: &'static str,
) -> Result<(), VaultBindingUnsupportedError> {
    if requests_vault_binding(env) {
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
            spec.env(),
            "the worker does not advertise secret substitution, so no egress proxy can substitute the sentinel",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
