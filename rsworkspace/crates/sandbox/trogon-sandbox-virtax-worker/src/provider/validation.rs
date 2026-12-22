use trogon_sandbox_contract::{
    BootMode, CommandExecution, IsolationTier, LeasePrewarm, OutputRetention, PrivilegedAccess,
    ProviderDispatchPayload, SandboxImage, StreamedOutput, WorkspaceSource,
};

use super::native::{Provisioning, valid_env};
use crate::PROVIDER;
use crate::provider::Provider;
use crate::provider_error::ProviderError;
use trogon_sandbox_protocol::reject_unsupported_device;

impl Provider {
    pub(super) fn validate(&self, dispatch: &ProviderDispatchPayload) -> Result<Provisioning, ProviderError> {
        let request = &dispatch.request;
        let spec = &request.spec;
        reject_unsupported_device(
            spec,
            &crate::capability_profile(
                self.config.cpus,
                self.config.memory_mib,
                &self.config.image,
                self.config.max_leases,
            ),
        )?;
        if !matches!(
            spec.image(),
            SandboxImage::Registry { reference, pull_secret: None }
                if reference.allowlist_string() == self.config.image
        ) {
            return Err(ProviderError::Rejected(
                "lease image must name the configured Virtax OCI image",
            ));
        }
        if !matches!(spec.workspace(), WorkspaceSource::Empty(_))
            || !spec.mounts().is_empty()
            || !spec.drives().is_empty()
            || !dispatch.resolved_drives.is_empty()
            || !request.host_imports.is_empty()
            || !spec.exposed_ports().is_empty()
            || spec.snapshot_out().is_some()
        {
            return Err(ProviderError::Rejected(
                "Virtax requires an empty workspace and no ports, snapshots or mounts",
            ));
        }
        if request.provider_pref.as_slice() != [PROVIDER]
            || request.isolation_tier.is_some_and(|tier| tier != IsolationTier::FullVm)
            || request.region.is_some()
            || !request.fallback_regions.is_empty()
        {
            return Err(ProviderError::Rejected(
                "Virtax requires explicit placement without region options",
            ));
        }
        if spec.privileged() != PrivilegedAccess::Denied
            || spec.boot_mode() != BootMode::EntrypointDefault
            || spec.wasi_capabilities().is_some()
            || spec.fs_policy().is_some_and(|policy| !policy.is_empty())
            || !spec.secret_bindings().is_empty()
            || !spec.platform().is_default()
        {
            return Err(ProviderError::Rejected(
                "Virtax does not support the requested runtime or security options",
            ));
        }
        if request.name.is_some()
            || request.prewarm != LeasePrewarm::Regular
            || spec.no_ttl().is_unbounded()
            || request.ttl_seconds == 0
        {
            return Err(ProviderError::Rejected("Virtax requires an unnamed lease with a TTL"));
        }
        if request
            .required_capabilities
            .as_ref()
            .is_some_and(|required| required.needs_cpu_time_limit.is_required())
        {
            return Err(ProviderError::Rejected(
                "Virtax does not enforce cumulative lease CPU time",
            ));
        }
        Provisioning::new(&self.config, request)
    }
}

pub(super) fn command(request: &trogon_sandbox_contract::RunCommandRequest) -> Result<(), ProviderError> {
    if !matches!(request.execution, CommandExecution::Attached)
        || request.stream_output != StreamedOutput::Disabled
        || request.output_retention != OutputRetention::Buffer
        || request.require_launch_cancellation.is_required()
    {
        return Err(ProviderError::Rejected("Virtax accepts buffered foreground commands"));
    }
    if request.command.first().is_none_or(String::is_empty)
        || request.command.iter().any(|arg| arg.contains('\0'))
        || !valid_env(request.env.as_map())
        || request
            .cwd
            .as_deref()
            .is_some_and(|dir| dir.is_empty() || dir.contains('\0'))
        || !(1..=300).contains(&request.timeout_seconds)
    {
        return Err(ProviderError::Rejected("invalid Virtax command or timeout"));
    }
    Ok(())
}
