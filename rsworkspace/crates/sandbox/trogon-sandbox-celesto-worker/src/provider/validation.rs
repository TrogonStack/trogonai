use trogon_sandbox_contract::{
    BootMode, IsolationTier, LeasePrewarm, NetworkPolicy, PrivilegedAccess, ProviderDispatchPayload, SandboxImage,
    WorkspaceSource,
};
use trogon_sandbox_protocol::{options_for, reject_unknown_keys};

use crate::PROVIDER;
use crate::cwd;
use crate::provider::Provider;
use crate::provider_error::ProviderError;

impl Provider {
    pub(super) fn validate(&self, dispatch: &ProviderDispatchPayload) -> Result<(), ProviderError> {
        let request = &dispatch.request;
        let spec = &request.spec;
        let size = self.config.size;
        if !matches!(
            spec.image(),
            SandboxImage::Registry { reference, pull_secret: None }
                if reference.allowlist_string() == self.config.template
        ) {
            return Err(ProviderError::Rejected(
                "lease image must name the configured Celesto template",
            ));
        }
        if spec.memory_mib().get() != size.memory_mib()
            || spec
                .vcpu_millis()
                .is_some_and(|millicpu| millicpu != size.vcpus() * 1000)
            || spec.disk_mib().is_some_and(|disk| disk != size.disk_mib())
        {
            return Err(ProviderError::Rejected(
                "lease resources must match the configured Celesto size",
            ));
        }
        if !matches!(spec.network_policy(), None | Some(NetworkPolicy::AllowAll)) {
            return Err(ProviderError::Rejected(
                "Celesto worker only supports unrestricted networking",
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
                "Celesto requires an empty workspace and no ports, snapshots or mounts",
            ));
        }
        if !request.provider_pref.contains(&PROVIDER)
            || request
                .isolation_tier
                .is_some_and(|tier| tier != IsolationTier::MicroVm)
            || request.region.is_some()
            || !request.fallback_regions.is_empty()
            || options_for(PROVIDER, request.native.as_ref())
                .and_then(|options| reject_unknown_keys(&options, &[]))
                .is_err()
        {
            return Err(ProviderError::Rejected(
                "Celesto requires explicit placement without region or native options",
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
                "Celesto does not support the requested runtime or security options",
            ));
        }
        if request.name.is_some()
            || request.prewarm != LeasePrewarm::Regular
            || spec.no_ttl().is_unbounded()
            || request.ttl_seconds == 0
            || spec
                .working_dir()
                .is_some_and(|dir| !dir.starts_with('/') || !cwd::validate(dir))
        {
            return Err(ProviderError::Rejected(
                "Celesto requires an unnamed lease with a TTL and an absolute working directory",
            ));
        }
        if request
            .required_capabilities
            .as_ref()
            .is_some_and(|required| required.needs_cpu_time_limit.is_required())
        {
            return Err(ProviderError::Rejected(
                "Celesto does not enforce cumulative lease CPU time",
            ));
        }
        Ok(())
    }
}
