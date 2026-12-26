use std::collections::BTreeMap;

use trogon_sandbox_contract::{
    BootMode, CommandEnv, EnvVarName, LeasePrewarm, LeaseRequest, NetworkPolicy, PlatformOptions,
    ProviderCapabilityProfile, ProviderDispatchPayload, SandboxImage, SandboxSpec, WorkspaceSource,
};
use trogon_sandbox_protocol::{
    ProfileSatisfies as _, options_for, reject_unknown_keys, reject_unsupported_guest, reject_unsupported_privileged,
    reject_unsupported_resources, reject_unsupported_vault_binding,
};
use trogon_sandbox_wasmkernel_protocol::Who;

use crate::admitted_spec::AdmittedSpec;
use crate::constants::{MAX_LEASE_ENV_BYTES, PROVIDER};
use crate::spec_admission_error::SpecAdmissionError;
use crate::who::who_named;
use crate::working_dir::WorkingDir;

/// Refuses whatever a sandbox described by `profile` cannot honour, before anything is started.
///
/// Some fields of the spec are the broker's to enforce and are not looked at here. It ends a lease for its TTL, its
/// idle timeout and its idle policy, it keeps and discards command output as `retention` says, and it charges
/// `cpu_seconds`. A lease that needs its CPU time limited says so in `required_capabilities`, which is refused.
pub(crate) fn admit(
    dispatch: &ProviderDispatchPayload,
    profile: &ProviderCapabilityProfile,
) -> Result<AdmittedSpec, SpecAdmissionError> {
    check_request(&dispatch.request, profile)?;
    if !dispatch.resolved_drives.is_empty() {
        return Err(SpecAdmissionError::Drives);
    }
    let spec = &dispatch.request.spec;
    check_spec(spec, profile)?;
    let who = match spec.user() {
        None => Who::User,
        Some(name) => who_named(name).ok_or(SpecAdmissionError::User)?,
    };
    let working_dir = match spec.working_dir() {
        None => None,
        Some(path) => Some(WorkingDir::new(path).ok_or(SpecAdmissionError::WorkingDir)?),
    };
    Ok(AdmittedSpec {
        who,
        working_dir,
        env: lease_env(spec.env())?,
    })
}

fn check_request(request: &LeaseRequest, profile: &ProviderCapabilityProfile) -> Result<(), SpecAdmissionError> {
    if request.provider_pref != [PROVIDER] {
        return Err(SpecAdmissionError::Provider);
    }
    let tiers = &profile.isolation.supported_tiers;
    if request.isolation_tier.is_some_and(|tier| !tiers.contains(&tier)) {
        return Err(SpecAdmissionError::IsolationTier);
    }
    let required = request.required_capabilities.as_ref();
    if required.is_some_and(|required| !profile.satisfies(required)) {
        return Err(SpecAdmissionError::Capability);
    }
    if request.region.is_some() || !request.fallback_regions.is_empty() {
        return Err(SpecAdmissionError::Region);
    }
    reject_unknown_keys(&options_for(PROVIDER, request.native.as_ref())?, &[])?;
    if request.prewarm != LeasePrewarm::Regular {
        return Err(SpecAdmissionError::Prewarm);
    }
    if !request.host_imports.is_empty() {
        return Err(SpecAdmissionError::HostImports);
    }
    if request.name.is_some() && request.persistent.is_persistent() {
        return Err(SpecAdmissionError::Persistent);
    }
    Ok(())
}

fn check_spec(spec: &SandboxSpec, profile: &ProviderCapabilityProfile) -> Result<(), SpecAdmissionError> {
    reject_unsupported_resources(spec, profile)?;
    reject_unsupported_privileged(spec, profile)?;
    reject_unsupported_vault_binding(spec, profile)?;
    reject_unsupported_guest(spec, profile.placement.guest)?;
    let holds_image = matches!(
        spec.image(),
        SandboxImage::Registry { reference, pull_secret: None }
            if profile.placement.template.as_ref() == Some(&reference.allowlist_string())
    );
    let platform = PlatformOptions {
        guest: None,
        ..spec.platform().clone()
    };
    let refusals = [
        (!holds_image, SpecAdmissionError::Image),
        (
            !matches!(spec.workspace(), WorkspaceSource::Empty(_)),
            SpecAdmissionError::Workspace,
        ),
        (!spec.mounts().is_empty(), SpecAdmissionError::Mounts),
        (!spec.drives().is_empty(), SpecAdmissionError::Drives),
        (!spec.exposed_ports().is_empty(), SpecAdmissionError::ExposedPorts),
        (
            !matches!(spec.network_policy(), None | Some(NetworkPolicy::DenyAll)),
            SpecAdmissionError::Network,
        ),
        (spec.snapshot_out().is_some(), SpecAdmissionError::SnapshotOut),
        (
            spec.wasi_capabilities()
                .is_some_and(|grant| !grant.preopens.is_empty() || !grant.allowed_egress.is_empty()),
            SpecAdmissionError::WasiCapabilities,
        ),
        (
            spec.fs_policy().is_some_and(|policy| !policy.is_empty()),
            SpecAdmissionError::FsPolicy,
        ),
        (!spec.secret_bindings().is_empty(), SpecAdmissionError::SecretBindings),
        (!platform.is_default(), SpecAdmissionError::Platform),
    ];
    for (refused, error) in refusals {
        if refused {
            return Err(error);
        }
    }
    match spec.boot_mode() {
        // The guest has no entrypoint of its own, so there is none to leave out either.
        BootMode::EntrypointDefault | BootMode::Bare => Ok(()),
    }
}

fn lease_env(env: &BTreeMap<String, String>) -> Result<BTreeMap<EnvVarName, String>, SpecAdmissionError> {
    let bytes: usize = env.iter().map(|(name, value)| name.len() + value.len()).sum();
    if bytes > MAX_LEASE_ENV_BYTES {
        return Err(SpecAdmissionError::EnvTooLong);
    }
    env.iter()
        .map(|(name, value)| match EnvVarName::new(name) {
            Ok(name) if name.as_str() != CommandEnv::RESERVED_KEY => Ok((name, value.clone())),
            _ => Err(SpecAdmissionError::EnvName),
        })
        .collect()
}

#[cfg(test)]
mod tests;
