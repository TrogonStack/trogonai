use trogon_sandbox_contract::{
    BootMode, IsolationTier, LeasePrewarm, NetworkPolicy, PrivilegedAccess, ProviderDispatchPayload, SandboxImage,
    WorkspaceSource,
};
use trogon_sandbox_protocol::{options_for, reject_unknown_keys};

use crate::PROVIDER;
use crate::provider::Provider;
use crate::provider_error::ProviderError;

impl Provider {
    pub(super) fn validate(&self, dispatch: &ProviderDispatchPayload) -> Result<(), ProviderError> {
        let request = &dispatch.request;
        let spec = &request.spec;
        if !matches!(
            spec.image(),
            SandboxImage::Registry { reference, pull_secret: None }
                if reference.allowlist_string() == self.config.image
        ) {
            return Err(ProviderError::Rejected(
                "lease image must name the configured Virtax OCI image",
            ));
        }
        if spec.memory_mib().get() != self.config.memory_mib
            || spec
                .vcpu_millis()
                .is_some_and(|millicpu| millicpu != self.config.cpus * 1000)
            || spec.disk_mib().is_some()
        {
            return Err(ProviderError::Rejected(
                "lease resources must match the configured Virtax size",
            ));
        }
        if !matches!(spec.network_policy(), None | Some(NetworkPolicy::DenyAll)) {
            return Err(ProviderError::Rejected(
                "Virtax worker only supports network isolation without a NIC",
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
            || options_for(PROVIDER, request.native.as_ref())
                .and_then(|options| reject_unknown_keys(&options, &[]))
                .is_err()
        {
            return Err(ProviderError::Rejected(
                "Virtax requires explicit placement without region or native options",
            ));
        }
        if spec.privileged() != PrivilegedAccess::Denied
            || spec.boot_mode() != BootMode::EntrypointDefault
            || spec.wasi_capabilities().is_some()
            || !spec.env().is_empty()
            || spec.user().is_some()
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
            || spec.working_dir().is_some()
        {
            return Err(ProviderError::Rejected(
                "Virtax requires an unnamed lease with a TTL and no working directory override",
            ));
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
        Ok(())
    }
}

pub(super) fn command(request: &trogon_sandbox_contract::RunCommandRequest) -> Result<(), ProviderError> {
    use trogon_sandbox_contract::{CommandExecution, OutputRetention, StreamedOutput};
    if !matches!(request.execution, CommandExecution::Attached)
        || request.stream_output != StreamedOutput::Disabled
        || request.run_as_user.is_some()
        || request.cwd.is_some()
        || !request.env.is_empty()
        || !request.redact_values.is_empty()
        || request.output_retention != OutputRetention::Buffer
        || request.require_launch_cancellation.is_required()
    {
        return Err(ProviderError::Rejected(
            "Virtax accepts buffered foreground commands without runtime overrides",
        ));
    }
    if request.command.first().is_none_or(String::is_empty)
        || request.command.iter().any(|arg| arg.contains('\0'))
        || !(1..=300).contains(&request.timeout_seconds)
    {
        return Err(ProviderError::Rejected("invalid Virtax command or timeout"));
    }
    Ok(())
}
