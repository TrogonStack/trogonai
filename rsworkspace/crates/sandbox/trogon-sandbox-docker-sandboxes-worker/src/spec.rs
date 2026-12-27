use std::collections::BTreeMap;

use trogon_sandbox_contract::{
    BootMode, IdleAction, IsolationTier, LeasePrewarm, LeaseRequest, ProviderCapabilityProfile, ProviderKind,
    SandboxImage, WorkspaceSource,
};
use trogon_sandbox_protocol::ProfileSatisfies;

use crate::ProviderError;
use crate::api::CreateRequest;
use crate::constants::{CLOUD_COMPUTE, MAX_LEASE_TTL_SECONDS};

/// Decides the Docker Cloud compute for `request`, refusing what `profile` does not advertise.
pub(crate) fn prepare_create(
    request: &LeaseRequest,
    profile: &ProviderCapabilityProfile,
) -> Result<CreateRequest, ProviderError> {
    let spec = &request.spec;
    trogon_sandbox_protocol::reject_unsupported_privileged(spec, profile)?;
    trogon_sandbox_protocol::reject_unsupported_vault_binding(spec, profile)?;
    trogon_sandbox_protocol::reject_unsupported_resources(spec, profile)?;
    trogon_sandbox_protocol::reject_unsupported_guest(spec, profile.placement.guest)?;
    let SandboxImage::Registry {
        reference,
        pull_secret: None,
    } = spec.image()
    else {
        return Err(ProviderError::Unsupported(
            "a registry image without a pull secret is required",
        ));
    };
    if request
        .required_capabilities
        .as_ref()
        .is_some_and(|requirements| requirements.needs_cpu_time_limit.is_required())
    {
        return Err(ProviderError::CpuBudgetUnsupported {
            cpu_seconds: spec.cpu_seconds().get(),
        });
    }
    if !request.provider_pref.contains(&ProviderKind::DockerSandboxes)
        || request
            .isolation_tier
            .is_some_and(|tier| tier != IsolationTier::MicroVm)
        || !request
            .required_capabilities
            .as_ref()
            .is_none_or(|requirements| profile.satisfies(requirements))
    {
        return Err(ProviderError::Unsupported(
            "provider or capability requirements cannot be met",
        ));
    }
    if !matches!(spec.workspace(), WorkspaceSource::Empty(_))
        || !request.host_imports.is_empty()
        || !spec.mounts().is_empty()
        || !spec.drives().is_empty()
        || !spec.exposed_ports().is_empty()
    {
        return Err(ProviderError::Unsupported(
            "only an empty workspace without mounts, drives or ports is available",
        ));
    }
    let guest = profile.placement.guest;
    let mut platform = spec.platform().clone();
    platform.guest = None;
    if !platform.is_default() {
        return Err(ProviderError::Unsupported(
            "platform options other than the guest platform are unavailable",
        ));
    }
    if spec.network_policy().is_some()
        || spec.fs_policy().is_some_and(|policy| !policy.is_empty())
        || spec.user().is_some()
        || spec.wasi_capabilities().is_some()
        || !spec.secret_bindings().is_empty()
    {
        return Err(ProviderError::Unsupported(
            "host policies, user overrides and secret bindings are unavailable",
        ));
    }
    if !spec.retention().is_default()
        || spec.snapshot_out().is_some()
        || (request.name.is_some() && request.persistent.is_persistent())
        || request.prewarm != LeasePrewarm::Regular
        || request.native.is_some()
        || request.region.is_some()
        || !request.fallback_regions.is_empty()
    {
        return Err(ProviderError::Unsupported(
            "retention, snapshot, prewarm or placement options are unavailable",
        ));
    }
    if spec.no_ttl().is_unbounded() || !(1..=MAX_LEASE_TTL_SECONDS).contains(&request.ttl_seconds) {
        return Err(ProviderError::Unsupported(
            "a bounded lease of at most 24 hours is required",
        ));
    }
    if spec.idle_policy().is_some_and(|policy| {
        policy.stages().iter().any(|stage| stage.action != IdleAction::Release)
            || !policy.fits_within(MAX_LEASE_TTL_SECONDS)
    }) || spec
        .idle_timeout_seconds()
        .is_some_and(|seconds| seconds.get() > MAX_LEASE_TTL_SECONDS)
    {
        return Err(ProviderError::Unsupported(
            "idle handling can only release a bounded Docker Sandboxes lease",
        ));
    }
    if !valid_env(spec.env())
        || spec
            .working_dir()
            .is_some_and(|cwd| !cwd.starts_with('/') || !valid_path(cwd))
    {
        return Err(ProviderError::Unsupported(
            "environment or working directory is invalid",
        ));
    }
    if spec.boot_mode() == BootMode::EntrypointDefault && !spec.env().is_empty() {
        return Err(ProviderError::Unsupported(
            "lease environment values require bare boot and are delivered to foreground commands",
        ));
    }
    let (cpus, memory_mib) = CLOUD_COMPUTE
        .into_iter()
        .find(|(cpus, memory)| cpus * 1000 >= spec.vcpu_millis().unwrap_or(0) && *memory >= spec.memory_mib().get())
        .ok_or(ProviderError::Unsupported(
            "the requested CPU or memory exceeds a Docker Cloud compute size",
        ))?;
    Ok(CreateRequest {
        image_ref: reference.allowlist_string(),
        boot_mode: spec.boot_mode(),
        environment: BTreeMap::new(),
        ttl_seconds: Some(request.ttl_seconds),
        cpus,
        memory_mib,
        guest_architecture: guest.map(|runtime| runtime.architecture),
    })
}

pub(crate) fn valid_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 4096 && !path.contains('\0')
}

pub(crate) fn valid_env(env: &BTreeMap<String, String>) -> bool {
    env.len() <= 256
        && env.iter().all(|(name, value)| {
            let mut bytes = name.bytes();
            matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && !value.contains('\0')
        })
}

#[cfg(test)]
mod tests;
