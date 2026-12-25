use trogon_sandbox_contract::{
    LeasePersistence, LeasePrewarm, LeaseRequest, NetworkPolicy, PrivilegedAccess, SandboxImage, WorkspaceSource,
};

use crate::InstaboxProvider;
use crate::InstaboxProviderError;
use crate::check::ensure;
use crate::machine_size::MachineSize;

impl InstaboxProvider {
    /// Refuses everything this worker cannot honor, so a lease never starts with options it would ignore.
    pub(crate) fn validate_lease(&self, request: &LeaseRequest) -> Result<(), InstaboxProviderError> {
        let spec = &request.spec;
        self.check_image(spec.image())?;
        trogon_sandbox_protocol::reject_unsupported_vault_binding(
            spec,
            &crate::profile::capability_profile(&self.config),
        )?;
        ensure(
            !request
                .required_capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.needs_cpu_time_limit.is_required()),
            InstaboxProviderError::Rejected("cumulative CPU time limits are unavailable on InstaBox"),
        )?;
        ensure(
            spec.privileged() == PrivilegedAccess::Denied,
            InstaboxProviderError::Rejected("privileged access is unavailable on InstaBox"),
        )?;
        ensure(
            matches!(spec.workspace(), WorkspaceSource::Empty(_))
                && spec.mounts().is_empty()
                && spec.drives().is_empty(),
            InstaboxProviderError::Rejected("workspace sources, remote mounts and drives are unavailable on InstaBox"),
        )?;
        ensure(
            matches!(spec.network_policy(), None | Some(NetworkPolicy::AllowAll)),
            InstaboxProviderError::Rejected("network policies are unavailable on InstaBox"),
        )?;
        ensure(
            spec.fs_policy().is_none_or(|policy| policy.is_empty())
                && spec.secret_bindings().is_empty()
                && spec.platform().is_default()
                && spec.user().is_none(),
            InstaboxProviderError::Rejected(
                "filesystem policy, secret bindings, platform and user options are unavailable",
            ),
        )?;
        ensure(
            spec.disk_mib().is_none(),
            InstaboxProviderError::Rejected("a disk size cannot be requested on InstaBox"),
        )?;
        // The create body names the size this request is fitted to.
        MachineSize::fit(spec.vcpu_millis(), spec.memory_mib())?;
        ensure(
            request.ttl_seconds > 0
                && request.persistent == LeasePersistence::Ephemeral
                && request.prewarm == LeasePrewarm::Regular,
            InstaboxProviderError::Rejected("lease must be ephemeral, not prewarmed and have a ttl"),
        )?;
        if let Some(cwd) = spec.working_dir() {
            ensure(
                cwd.starts_with('/') && cwd != "/" && !cwd.contains('\0'),
                InstaboxProviderError::Rejected("working directory must be an absolute path below the root"),
            )?;
        }
        Ok(())
    }

    fn check_image(&self, image: &SandboxImage) -> Result<(), InstaboxProviderError> {
        match image {
            SandboxImage::Registry {
                reference,
                pull_secret: None,
            } if reference.allowlist_string() == self.config.template.as_str() => Ok(()),
            SandboxImage::Registry { reference, .. }
                if reference.allowlist_string() == self.config.template.as_str() =>
            {
                Err(InstaboxProviderError::Rejected(
                    "image pull secrets are unavailable on InstaBox",
                ))
            }
            SandboxImage::NativeSnapshot { .. } => Err(InstaboxProviderError::Rejected(
                "native snapshot restore is unavailable on InstaBox",
            )),
            _ => Err(InstaboxProviderError::Rejected(
                "the image is not the template this worker serves",
            )),
        }
    }
}
